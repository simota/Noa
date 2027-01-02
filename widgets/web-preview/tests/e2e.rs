use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Barrier, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use web_preview::browser::find::{self, OVERRIDE_VARIABLE};
use web_preview::client::{Client, Link};
use web_preview::error::{Error, ErrorCode, Result};
use web_preview::frame::{Rgba, decode, encode_png};
use web_preview::link::{HostLink, LinkEvent};
use web_preview::model::{
    Annotation, Appearance, Colors, Connection, CssRect, FrameMeta, FrozenFrame, ImageFormat, Load,
    Mark, Motion, SessionView, Target, Viewport,
};
use web_preview::movie::Movie;
use web_preview::paths;
use web_preview::proposal::Trial;
use web_preview::review::{Decision, Seen};
use web_preview::wire::{
    Button, HistoryStep, InputEvent, MarkRequest, Mods, Reply, Request, UploadTo,
    replaced_by_another_open,
};

const CONTROL: &str = env!("CARGO_BIN_EXE_web-preview-control");
const ROOTS: &str = "NOA_WEB_PREVIEW_E2E_ROOTS";
const INDEX: &str = include_str!("fixture/index.html");
const WIDE: &str = include_str!("fixture/wide.html");
const INLINE: &str = include_str!("fixture/inline.html");
const TELLS_CONDITIONS: &str = "const conditions = () =>\
    (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light') + '/' +\
    (matchMedia('(prefers-reduced-motion: reduce)').matches ? 'less' : 'full');";
const LOCAL_FILE: &str = "/etc/hosts";
const LONG: Duration = Duration::from_secs(30);
const GONE_LIMIT: Duration = Duration::from_secs(10);
const GONE_LIMIT_WITHOUT_HOST_AND_GUARD: Duration = Duration::from_secs(180);
const POLL: Duration = Duration::from_millis(10);
const LOOK_AT_PROCESSES: Duration = Duration::from_millis(100);
const DAY_IN_MS: u64 = 24 * 60 * 60 * 1_000;
const COOKIE_SECRET: &str = "e2e-cookie-4f1d9c";
const BODY_SECRET: &str = "e2e-body-55d0ce";
const LOGGED_SECRETS: [&str; 2] = ["e2e-array-81b2e7", "e2e-argument-c07a35"];
const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [200, 30, 30];
const BLUE: [u8; 3] = [20, 90, 200];
const GREEN: [u8; 3] = [20, 140, 60];
const COLOUR_TOLERANCE: u8 = 24;

type Scenario = (&'static str, fn(&World));

const SCENARIOS: &[Scenario] = &[
    ("a page loads and has its title", loads),
    ("clicks arrive by selector and by point", clicks),
    (
        "a click reaches what shows only in part or on two lines",
        clicks_on_parts,
    ),
    (
        "a promise that never settles does not stop the annotations",
        freezes_beside_a_promise,
    ),
    ("Japanese text is typed into a field", types),
    (
        "the body of an answer is read without its secrets",
        reads_bodies,
    ),
    (
        "a slow or missing connection holds for all of a tab",
        imitates_connections,
    ),
    (
        "colours and motion are told to all of a tab",
        tells_an_appearance,
    ),
    ("chosen and dropped pictures reach the page", uploads),
    (
        "pictures reach a drop zone of every effect and no folder does",
        drops,
    ),
    (
        "a file chooser ends with its frame and not with an address",
        chooser_ends,
    ),
    (
        "a file chooser stays until its input has taken a picture",
        chooser_stays,
    ),
    (
        "a file chooser takes as many pictures as its input does now",
        chooser_counts,
    ),
    (
        "a file chooser is for the window that opened it alone",
        chooser_of_one_window,
    ),
    (
        "a file input for one picture refuses a drop of two",
        drops_on_an_input,
    ),
    (
        "a file input of another site refuses a drop of two pictures",
        drops_on_another_site,
    ),
    (
        "a file input of an XHTML page refuses a drop of two pictures",
        drops_on_xhtml,
    ),
    (
        "a file chooser stays when its page takes the dropped picture",
        drops_that_the_page_takes,
    ),
    (
        "pictures go on after the frame that was given one is gone",
        gives_after_a_frame,
    ),
    (
        "pictures go on after the page or frame that was given one moved",
        gives_after_a_move,
    ),
    (
        "pictures go on after a frame that removes itself was given one",
        gives_after_a_frame_that_ends_itself,
    ),
    (
        "a file chooser stays when the page empties its input at a drop",
        drops_that_empty_the_input,
    ),
    (
        "a picture dropped where nothing takes it leaves the page",
        drops_that_nothing_takes,
    ),
    (
        "a file chooser ends when a drop zone fills its input",
        drops_that_fill_the_input,
    ),
    (
        "a double click opens one file chooser",
        chooser_of_a_double_click,
    ),
    (
        "pictures dropped beside every element reach the page",
        drops_beside_the_elements,
    ),
    ("a console error and a failed request are listed", reports),
    (
        "a click waits for its condition while a person goes on",
        waits_for_a_condition,
    ),
    (
        "what fails after a click is counted for that click",
        counts_what_follows,
    ),
    (
        "a load is judged by its own errors alone",
        judges_a_load_by_itself,
    ),
    (
        "a covered element is not clicked and a usual overlay is",
        refuses_covered_clicks,
    ),
    (
        "a confirm is accepted by its message alone",
        accepts_a_confirm,
    ),
    (
        "keys, a cleared field and a size reach the page as it stands",
        presses_and_clears,
    ),
    (
        "an outline is enough to fill and send a form",
        outlines_a_form,
    ),
    (
        "an exception names its callers",
        names_the_callers_of_an_exception,
    ),
    ("secrets appear in no output", hides_secrets),
    ("screenshots have their sizes and are complete", screenshots),
    (
        "a screenshot outlives a change of the page",
        screenshots_of_a_moving_page,
    ),
    (
        "a recording has a plain and an annotated video",
        records_with_notes,
    ),
    (
        "a screenshot has a plain and an annotated picture",
        annotated_screenshot,
    ),
    ("before and after stand side by side", compares),
    ("a person and an agent carry a review to and fro", reviews),
    ("an agent annotates and the person decides", raises),
    (
        "an agent annotates only a page it can show as it is",
        raises_only_what_it_sees,
    ),
    (
        "a person tries what an agent proposes and the page is held to the choice",
        offers_ways,
    ),
    (
        "what a proposal changes is measured on moving, nested and many elements",
        measures_ways,
    ),
    (
        "a trial ends with its page, its question and its window",
        ends_a_trial,
    ),
    (
        "an agent repeats the steps of a person and sees what changed",
        repeats_the_steps,
    ),
    (
        "every kind of step is kept and repeated",
        repeats_every_kind,
    ),
    (
        "a password is not kept and a person enters it in a replay",
        stops_at_a_password,
    ),
    (
        "a replay names what it cannot repeat or find",
        names_what_it_cannot_repeat,
    ),
    (
        "a person takes a page over from a replay",
        takes_over_a_replay,
    ),
    ("a large page is recorded in full", records_a_large_page),
    (
        "a box stays on a page that never stands still",
        keeps_the_box_on_a_busy_page,
    ),
    (
        "a box stands only where its element was measured",
        boxes_and_scrolls,
    ),
    ("live frames follow the viewport", live_frames),
    ("elements are picked where the picture shows them", picks),
    (
        "local files outside the worktree stay closed",
        refuses_files,
    ),
    (
        "a directory without a worktree opens no file",
        needs_a_worktree,
    ),
    ("content that a page makes works", page_made_content),
    ("a frame inside a frame of other sites logs", nested_sites),
    ("a popup is a tab and its opener goes on", popup),
    ("pages in two tabs work together", works_across_tabs),
    (
        "a frozen page stops the input of its popup until it goes on",
        acts_beside_a_frozen_opener,
    ),
    (
        "a frozen page does not hold up a popup that cannot reach it",
        acts_beside_a_frozen_page_it_cannot_reach,
    ),
    (
        "a tab that closes itself gives way to its opener",
        closes_itself,
    ),
    ("tabs are opened, chosen and closed", manages_tabs),
    ("a window follows the tab that is chosen", follows_the_tab),
    ("a recording goes on behind a popup", records_beside_a_popup),
    (
        "a link and a frame of another site open popups as tabs",
        popups_of_links_and_frames,
    ),
    (
        "a popup that its opener writes is shown",
        shows_a_written_popup,
    ),
    (
        "tabs outlast a browser that is asked to end",
        tabs_after_an_end,
    ),
    ("a popup opens no local file", popup_of_a_local_file),
    ("a popup too many is closed and named", too_many_popups),
    (
        "another browser takes every tab over",
        tabs_in_another_browser,
    ),
    ("every tab comes back after a crash", tabs_after_a_crash),
    (
        "close with several tabs leaves nothing behind",
        ends_with_tabs,
    ),
    ("an animation is shown to its end", animation),
    (
        "clicks and lookups by selector do not disturb each other",
        clicks_and_lookups,
    ),
    (
        "another window ends the freeze of one that is gone",
        unfreezes_for_another,
    ),
    ("a crash names the page or the browser", crashes),
    ("a press on a page that is gone reaches no page", late_press),
    (
        "a request aimed at a replaced page is refused",
        aimed_at_a_replaced_page,
    ),
    (
        "text is copied and cut out of the page and its frames",
        copies,
    ),
    (
        "an option is chosen by the mouse and by keys",
        chooses_options,
    ),
    ("a download that is stopped is named", names_a_download),
    ("a page in an endless loop can be left", leaves_a_busy_page),
    ("a title follows the script of the page", follows_the_title),
    ("an address opened twice in a row loads", opened_twice),
    (
        "IDs rise over a restart and a clock that lies behind",
        ids_rise,
    ),
    ("close leaves nothing behind", ends_by_close),
    ("killing the host leaves nothing behind", ends_without_host),
    (
        "killing the guard leaves nothing behind",
        ends_without_guard,
    ),
    (
        "killing host and guard leaves nothing behind",
        ends_without_both,
    ),
];

fn main() -> ExitCode {
    let mut words = Vec::new();
    let mut skipped = Vec::new();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--skip" => skipped.push(arguments.next().expect("--skip names a scenario")),
            "--list" => {
                for (name, _) in SCENARIOS {
                    println!("{name}: test");
                }
                return ExitCode::SUCCESS;
            }
            option if option.starts_with('-') => {}
            _ => words.push(argument),
        }
    }
    let chosen: Vec<&Scenario> = SCENARIOS
        .iter()
        .filter(|(name, _)| words.is_empty() || words.iter().any(|word| name.contains(word)))
        .filter(|(name, _)| !skipped.iter().any(|word| name.contains(word)))
        .collect();
    if chosen.is_empty() {
        println!("e2e: no scenario is named like {words:?}");
        return ExitCode::SUCCESS;
    }
    let roots = std::env::var_os(ROOTS);
    let named = match roots {
        Some(_) => None,
        None => std::env::var_os(OVERRIDE_VARIABLE),
    };
    let roots = roots.map_or_else(find::default_roots, |roots| {
        std::env::split_paths(&roots).collect()
    });
    let search = find::find(None, named.as_deref(), None, &roots).unwrap();
    let Some(browser) = search.browser else {
        println!("e2e: SKIPPED: no Chrome, Chromium, Edge or Brave found");
        for path in search.searched {
            println!("e2e:   searched {path}");
        }
        return ExitCode::SUCCESS;
    };
    println!("e2e: {}", browser.display());
    let world = World::new(browser.into_os_string());
    let mut failed = Vec::new();
    for (name, scenario) in &chosen {
        let started = Instant::now();
        let passed = catch_unwind(AssertUnwindSafe(|| scenario(&world))).is_ok();
        let outcome = if passed { "ok" } else { "FAILED" };
        let seconds = started.elapsed().as_secs_f64();
        println!("e2e: {outcome:6} {seconds:5.1} s  {name}");
        if !passed {
            failed.push(name);
        }
    }
    drop(world);
    if !failed.is_empty() {
        println!(
            "e2e: {} of {} failed: {failed:?}",
            failed.len(),
            chosen.len()
        );
        return ExitCode::FAILURE;
    }
    if chosen.len() == SCENARIOS.len() {
        println!("e2e: ok");
    } else {
        println!(
            "e2e: {} of {} scenarios passed",
            chosen.len(),
            SCENARIOS.len()
        );
    }
    ExitCode::SUCCESS
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn until<T>(limit: Duration, what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "not within {limit:?}: {what}");
        thread::sleep(POLL);
    }
}

fn temporary() -> TempDir {
    const LONGEST_BASE_OF_A_SOCKET: usize = 48;
    let directory = tempfile::tempdir().unwrap();
    let length = directory.path().canonicalize().unwrap().as_os_str().len();
    if length <= LONGEST_BASE_OF_A_SOCKET {
        directory
    } else {
        tempfile::tempdir_in("/tmp").unwrap()
    }
}

fn git_init(directory: &Path) {
    let done = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["init", "--quiet"])
        .status()
        .unwrap();
    assert!(done.success());
}

fn file_url(path: &Path) -> String {
    format!("file://{}", path.canonicalize().unwrap().display())
}

struct World {
    shared: Session,
    site: Site,
    _places: TempDir,
}

impl World {
    fn new(browser: OsString) -> World {
        let places = temporary();
        let (state, runtime) = (places.path().join("state"), places.path().join("run"));
        fs::create_dir(&runtime).unwrap();
        let of_git = std::env::vars_os().map(|(name, _)| name);
        let of_git = of_git.filter(|name| name.as_encoded_bytes().starts_with(b"GIT_"));
        // SAFETY: no other thread of this process runs yet.
        unsafe {
            of_git.for_each(|name| std::env::remove_var(name));
            std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("NOA_WEB_PREVIEW_STATE_DIR", state);
            std::env::set_var("NOA_WEB_PREVIEW_RUNTIME_DIR", runtime);
            std::env::set_var(OVERRIDE_VARIABLE, browser);
        }
        World {
            shared: Session::in_a_worktree(),
            site: Site::start(),
            _places: places,
        }
    }
}

#[derive(Clone, Debug)]
struct Hit {
    path: String,
    cookie: Option<String>,
}

struct Site {
    port: u16,
    hits: Arc<Mutex<Vec<Hit>>>,
}

struct Page {
    after: Duration,
    kind: &'static str,
    headers: String,
    body: String,
}

fn html(body: impl Into<String>) -> Option<Page> {
    Some(Page {
        after: Duration::ZERO,
        kind: "text/html; charset=utf-8",
        headers: String::new(),
        body: body.into(),
    })
}

fn document(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8>\
         <meta name=viewport content='width=device-width, initial-scale=1'>\
         <link rel=icon href='data:,'><title>{title}</title>\
         <style>body {{ margin: 0; background: rgb(255, 255, 255) }}</style>{body}"
    )
}

fn page_at(path: &str, port: u16) -> Option<Page> {
    let named = |title: &str, body: &str| html(document(title, body));
    match path {
        "/" => {
            let mut page = html(INDEX)?;
            page.headers = format!("Set-Cookie: session={COOKIE_SECRET}; Path=/\r\n");
            Some(page)
        }
        "/wide.html" => html(WIDE),
        "/inline.html" => html(INLINE),
        "/inner" => named(
            "Inner",
            "<div id=inside style='position: absolute; left: 30px; top: 50px; width: 90px;\
             height: 70px; background: rgb(20, 90, 200)'></div>\
             <script>console.log('the inner frame is ready')</script>",
        ),
        "/traffic" => named(
            "Traffic",
            &format!(
                "<iframe src='http://localhost:{port}/traffic-frame'></iframe>\
                 <button id=open style='width: 100px; height: 40px'\
                 onclick=\"window.open('/')\">open</button>\
                 <script>const ask = path => fetch(path).then(r => r.status, () => 'failed');\
                 const askTheFrame = () => new Promise(done => {{\
                 onmessage = event => done(event.data); frames[0].postMessage('', '*'); }});</script>"
            ),
        ),
        "/traffic-frame" => named(
            "Frame",
            "<script>onmessage = async event => { const status = await fetch('/api/failing?frame')\
             .then(r => r.status, () => 'failed');\
             event.source.postMessage(navigator.onLine + ' ' + status, '*'); }</script>",
        ),
        "/conditions" => named(
            "Conditions",
            &format!(
                "<style>body {{ background: rgb(220, 30, 30) }}\
                 @media (prefers-color-scheme: dark) {{ body {{ background: rgb(20, 90, 200) }} }}\
                 </style><button id=open style='width: 100px; height: 40px'\
                 onclick=\"window.open('/conditions')\">open</button>\
                 <iframe src='http://localhost:{port}/conditions-frame'></iframe>\
                 <script>{TELLS_CONDITIONS} const first = conditions(); const heard = [];\
                 matchMedia('(prefers-color-scheme: dark)').onchange = () => heard.push(conditions());\
                 const ofTheFrame = () => new Promise(done => {{\
                 onmessage = event => done(event.data); frames[0].postMessage('', '*'); }});</script>"
            ),
        ),
        "/conditions-frame" => named(
            "Frame",
            &format!(
                "<script>{TELLS_CONDITIONS} const first = conditions();\
                 onmessage = event => event.source.postMessage(first + ' ' + conditions(), '*')\
                 </script>"
            ),
        ),
        "/api/failing" | "/api/failing?frame" => {
            let mut page = html(format!(
                r#"{{"error":"在庫サービスが応答しません","session":"{BODY_SECRET}","path":"{path}"}}"#
            ))?;
            page.kind = "application/json";
            Some(page)
        }
        "/api/long" => {
            let mut page = html("0123456789".repeat(10_000))?;
            page.kind = "text/plain";
            Some(page)
        }
        "/api/picture" => {
            let mut page = html("\u{1}\0\u{2}")?;
            page.kind = "image/png";
            Some(page)
        }
        "/secrets" => {
            let [array, argument] = LOGGED_SECRETS;
            named(
                "Secrets",
                &format!(
                    "<script>console.log(Object.assign([1], {{Authorization: '{array}'}}));\
                     console.log('Cookie:', '{argument}');\
                     fetch('/items').then(() => console.log('secrets are logged'));</script>"
                ),
            )
        }
        "/outer" => named(
            "Outer",
            &format!("<iframe src='http://localhost:{port}/middle'></iframe>"),
        ),
        "/middle" => named(
            "Middle",
            &format!("<iframe src='http://nested.localhost:{port}/innermost'></iframe>"),
        ),
        "/innermost" => named(
            "Innermost",
            "<script>console.log('from the innermost frame')</script>",
        ),
        "/copy" => named(
            "Copy",
            &format!(
                "<style>* {{ margin: 0; border: 0 }}</style>\
                 <textarea id=here style='width: 200px; height: 50px'>from the page</textarea>\
                 <p id=text>a paragraph</p><input id=secret type=password value=hidden>\
                 <iframe src='http://localhost:{port}/copied' style='position: absolute;\
                 left: 0; top: 200px; width: 200px; height: 100px'></iframe>"
            ),
        ),
        "/copied" => named(
            "Copied",
            "<textarea onclick='this.select()' style='width: 200px; height: 100px'>\
             from the frame</textarea>",
        ),
        "/select" => named(
            "Select",
            &format!(
                "<select id=one style='position: absolute; left: 0; top: 0; width: 150px;\
                 height: 30px'><option>red<option disabled>grey<option>green\
                 <optgroup label=more><option>blue</select>\
                 <iframe src='http://localhost:{port}/chosen' style='position: absolute; border: 0;\
                 left: 0; top: 300px; width: 300px; height: 200px'></iframe>\
                 <script>window.heard = []; for (const kind of ['input', 'change'])\
                 one.addEventListener(kind, () => heard.push(kind + ' ' + one.value));\
                 addEventListener('message', (event) => heard.push(event.data))</script>"
            ),
        ),
        "/chosen" => named(
            "Chosen",
            "<dialog id=box style='margin: 0; padding: 0; border: 0'>\
             <select id=two style='width: 150px; height: 30px'><option>first<option>second</select>\
             </dialog><script>box.showModal();\
             two.onchange = () => parent.postMessage('frame ' + two.value, '*')</script>",
        ),
        "/parts" => named(
            "Parts",
            "<div id=tall style='height: 4000px'></div>\
             <button id=wide style='width: 4000px'>wide</button>\
             <p style='width: 300px'><span style='display: inline-block; width: 200px'></span>\
             <a id=lines>first<br>2</a></p>\
             <script>addEventListener('click', (event) => { window.clicked = event.target.id })</script>",
        ),
        "/files" => named(
            "Files",
            &format!(
                "<a id=leave href='file://{LOCAL_FILE}'>leave</a>\
                 <iframe src='file://{LOCAL_FILE}'></iframe>"
            ),
        ),
        "/opener" => named(
            "Opener",
            "<button id=open style='width: 100px; height: 40px'\
             onclick=\"window.open('/popup')\">open</button><input id=field>",
        ),
        "/shop" => named(
            "Shop",
            "<button id=pay onclick=\"window.open('/pay')\">pay</button><p id=state>waiting</p>\
             <script>localStorage.cart = 'tea'; document.cookie = 'login=mika';\
             addEventListener('message', (event) => { state.textContent = event.data })</script>",
        ),
        "/writes" | "/writes-marked" => named(
            "Writes",
            "<button id=open onclick=\"const marked = location.pathname != '/writes';\
             const w = window.open(marked ? 'about:blank#pay' : ''); w.document.title = 'Written';\
             w.document.body.innerHTML = '<button id=ok style=&quot;width: 390px; height: 800px;\
             background: rgb(20, 90, 200)&quot;>ok</button>';\
             w.document.querySelector('button').onclick = () => { window.heard = 'ok' }\">open</button>",
        ),
        "/pay" => named(
            "Pay",
            "<button id=done onclick=\"opener.postMessage('paid', '*'); window.close()\">done</button>\
             <button id=tell onclick=\"opener.postMessage('asked', '*')\">tell</button>\
             <p id=cart></p><script>cart.textContent = localStorage.cart + ' ' + document.cookie</script>",
        ),
        "/links" => named(
            "Links",
            &format!(
                "<a id=link href='/popup' target=_blank style='position: absolute; top: 0'>link</a>\
                 <iframe src='http://localhost:{port}/framed-opener' style='position: absolute;\
                 left: 0; top: 100px; width: 200px; height: 100px; border: 0'></iframe>"
            ),
        ),
        "/framed-opener" => named(
            "Framed opener",
            "<style>* { margin: 0 }</style><button style='width: 200px; height: 100px'\
             onclick=\"window.open('/second')\">open</button>",
        ),
        "/file-popup" => named(
            "File popup",
            &format!(
                "<button id=open onclick=\"window.open('file://{LOCAL_FILE}')\">open</button>"
            ),
        ),
        "/animation" => named(
            "Animation",
            "<div id=box style='width: 50px; height: 50px; background: rgb(200, 30, 30)'></div>\
             <script>function start() {\
               let step = 0;\
               const next = () => {\
                 step += 1;\
                 box.style.marginLeft = step * 4 + 'px';\
                 if (step < 60) return requestAnimationFrame(next);\
                 document.body.style.background = 'rgb(20, 140, 60)';\
                 window.isOver = true;\
               };\
               requestAnimationFrame(next);\
             }</script>",
        ),
        "/spoofed" => named(
            "Spoofed",
            "<div id=mark style='position: absolute; left: 60px; top: 60px; width: 80px;\
             height: 40px; background: rgb(20, 140, 60)'></div>\
             <script>Object.defineProperty(window, 'visualViewport', {value: {width: 195}})</script>",
        ),
        "/list" => named(
            "List",
            "<div id=list style='height: 200px; overflow: auto'><div style='height: 60px'></div>\
             <button id=mark style='display: block; width: 80px; height: 40px'>a</button>\
             <div style='height: 900px'></div></div>",
        ),
        "/turning" => named(
            "Turning",
            "<style>@keyframes turn { to { transform: rotate(360deg) } }\
             #turning { width: 60px; height: 60px; background: rgb(20, 140, 60);\
             animation: turn 1s linear infinite }</style>\
             <button id=mark style='position: fixed; left: 120px; top: 20px; width: 80px;\
             height: 40px'>a</button><div id=turning></div><div style='height: 3000px'></div>",
        ),
        "/tall" => named(
            "Tall",
            "<div id=mark style='margin-top: 200px; width: 80px; height: 40px;\
             background: rgb(200, 30, 30)'></div><div style='height: 3000px'></div>",
        ),
        "/old" => named(
            "Old",
            "<a id=go href='/late'>go</a>\
             <div id=place style='position: absolute; left: 100px; top: 200px; width: 100px;\
             height: 100px; background: rgb(200, 30, 30)'></div>\
             <script>place.addEventListener('mousedown', () => fetch('/pressed-old'))</script>",
        ),
        "/late" => {
            let mut page = named(
                "Late",
                "<link rel=stylesheet href='/late.css'>\
                 <script>addEventListener('mousedown', () => fetch('/pressed-new'))</script>\
                 <p>late</p>",
            )?;
            page.after = Duration::from_secs(1);
            Some(page)
        }
        "/late.css" => Some(Page {
            after: Duration::from_millis(1_500),
            kind: "text/css",
            headers: String::new(),
            body: "p { color: rgb(20, 90, 200) }".into(),
        }),
        "/slow" => {
            let mut page = named("Slow", "slow")?;
            page.after = Duration::from_millis(500);
            Some(page)
        }
        "/upload" => named(
            "Upload",
            "<style>body > * { position: absolute; left: 20px; width: 200px; height: 40px }</style>\
             <input type=file id=one accept='image/*' style='top: 20px'>\
             <button id=pick style='top: 80px'>pick</button>\
             <div id=zone style='top: 140px; background: rgb(200, 30, 30)'></div>\
             <input type=file id=native multiple style='top: 200px'>\
             <script>\
               window.taken = [];\
               const take = async (way, files) => {\
                 for (const file of [...files]) {\
                   const image = new Image();\
                   image.src = URL.createObjectURL(file);\
                   await image.decode();\
                   await new Promise((done) => setTimeout(done, 300));\
                   taken.push([way, file.name, image.naturalWidth]);\
                 }\
               };\
               one.onchange = () => take('one', one.files);\
               native.onchange = () => take('native', native.files);\
               pick.onclick = () => {\
                 const input = document.createElement('input');\
                 input.type = 'file';\
                 input.multiple = true;\
                 input.onchange = () => take('pick', input.files);\
                 input.click();\
               };\
               zone.ondragover = (event) => event.preventDefault();\
               zone.ondrop = (event) => {\
                 event.preventDefault();\
                 take('zone', event.dataTransfer.files);\
               };\
             </script>",
        ),
        "/drops" => named(
            "Drops",
            "<style>div { position: absolute; left: 20px; width: 200px; height: 40px;\
             background: rgb(200, 30, 30) }</style>\
             <div id=copy style='top: 20px'></div>\
             <div id=move style='top: 80px'></div>\
             <div id=link style='top: 140px'></div>\
             <script>\
               window.taken = [];\
               for (const zone of document.querySelectorAll('div')) {\
                 zone.ondragover = (event) => {\
                   event.preventDefault();\
                   event.dataTransfer.dropEffect = zone.id;\
                 };\
                 zone.ondrop = (event) => {\
                   event.preventDefault();\
                   taken.push([zone.id, event.dataTransfer.files.length]);\
                 };\
               }\
             </script>",
        ),
        "/choosers" => named(
            "Choosers",
            "<input type=file id=one><iframe src='/chooser'></iframe>\
             <script>\
               const frame = document.querySelector('iframe');\
               window.pick = () => frame.contentDocument.querySelector('input').click();\
             </script>",
        ),
        "/another-site" => named(
            "Another site",
            &format!(
                "<iframe src='http://localhost:{port}/counting' style='position: absolute;\
                 left: 0; top: 0; width: 300px; height: 200px; border: 0'></iframe>"
            ),
        ),
        "/xhtml" => Some(Page {
            kind: "application/xhtml+xml",
            ..html(
                "<html xmlns='http://www.w3.org/1999/xhtml'><head><title>XHTML</title>\
                 <meta name='viewport' content='width=device-width, initial-scale=1'/>\
                 <style>input { position: absolute; left: 20px; top: 20px; width: 200px;\
                 height: 40px; background: rgb(200, 30, 30) }</style></head>\
                 <body><input type='file' id='one'/></body></html>",
            )?
        }),
        "/busy-site" => named(
            "Busy site",
            &format!(
                "<iframe src='http://localhost:{port}/busy' style='position: absolute;\
                 left: 0; top: 0; width: 300px; height: 200px; border: 0'></iframe>\
                 <input type=file id=own style='position: absolute; top: 300px'>"
            ),
        ),
        "/own-frame" => named(
            "Own frame",
            "<iframe src='/ends-itself' style='position: absolute; left: 0; top: 0;\
             width: 300px; height: 200px; border: 0'></iframe>\
             <input type=file id=own style='position: absolute; top: 300px'>",
        ),
        "/ends-itself" => named(
            "Ends itself",
            "<style>input { position: absolute; left: 20px; top: 20px; width: 200px;\
             height: 40px; background: rgb(200, 30, 30) }</style><input type=file id=one>\
             <script>one.onchange = () => {\
               parent.taken = one.files.length;\
               parent.document.querySelector('iframe').remove();\
             };</script>",
        ),
        "/busy-later-site" => named(
            "Busy later site",
            &format!(
                "<iframe src='http://localhost:{port}/busy-later' style='position: absolute;\
                 left: 0; top: 0; width: 300px; height: 200px; border: 0'></iframe>\
                 <input type=file id=own style='position: absolute; top: 300px'>"
            ),
        ),
        "/busy-later" => named(
            "Busy later",
            "<style>input { position: absolute; left: 20px; top: 20px; width: 200px;\
             height: 40px; background: rgb(200, 30, 30) }</style><input type=file id=one>\
             <script>one.onchange = () => queueMicrotask(() => setTimeout(() => {\
               console.log('busy with the picture');\
               const end = Date.now() + 3000;\
               while (Date.now() < end);\
             }));</script>",
        ),
        "/busy" => named(
            "Busy",
            "<style>input { position: absolute; left: 20px; top: 20px; width: 200px;\
             height: 40px; background: rgb(200, 30, 30) }</style><input type=file id=one>\
             <script>one.onchange = () => {\
               console.log('busy with the picture');\
               const end = Date.now() + 3000;\
               while (Date.now() < end);\
             };</script>",
        ),
        "/counting" => named(
            "Counting",
            "<style>input { position: absolute; left: 20px; top: 20px; width: 200px;\
             height: 40px; background: rgb(200, 30, 30) }</style><input type=file id=one>\
             <script>one.onchange = () => console.log(`took ${one.files.length}`);</script>",
        ),
        "/blank" => named(
            "Blank",
            "<script>\
               document.ondragover = (event) => event.preventDefault();\
               document.ondrop = (event) => {\
                 event.preventDefault();\
                 window.taken = event.dataTransfer.files.length;\
               };\
             </script>",
        ),
        "/chooser" => named("Chooser", "<input type=file>"),
        "/waits" => named(
            "Waits",
            "<button id=slow onclick=\"setTimeout(() => { toast.hidden = false }, 11000)\">slow</button>\
             <button id=quick onclick=\"setTimeout(() => { toast.hidden = false }, 300)\">quick</button>\
             <button id=opens onclick=\"window.open('/popup')\">opens</button>\
             <button id=moves onclick=\"history.pushState({}, '', '/moved?a=1')\">moves</button>\
             <button id=person onclick='window.pressed = true' style='position: absolute;\
             left: 0; top: 200px; width: 100px; height: 40px'>person</button>\
             <p id=toast hidden>saved</p>\
             <script>window.clicks = 0; slow.addEventListener('click', () => clicks++);\
             opens.addEventListener('click', () => clicks++)</script>",
        ),
        "/fails" => named(
            "Fails",
            "<button id=begin onclick=\"fetch('/late-broken').catch(() => {})\">begin</button>\
             <button id=waits onclick='setTimeout(() => { done.hidden = false }, 2500)'>waits</button>\
             <button id=aborts onclick=\"const c = new AbortController();\
             fetch('/late', {signal: c.signal}).catch(() => {});\
             setTimeout(() => { c.abort(); left.hidden = false }, 200)\">aborts</button>\
             <p id=done hidden>done</p><p id=left hidden>left</p>",
        ),
        "/fixable" => named(
            "Fixable",
            "<script>if (!sessionStorage.isFixed) { console.error('still broken'); fetch('/broken') }</script>",
        ),
        "/covers" => named(
            "Covers",
            "<style>body > * { position: absolute; left: 20px; width: 200px; height: 40px }\
             #box { opacity: 0; position: absolute; inset: 0 }</style>\
             <button id=under style='top: 20px'>under</button>\
             <div id=over style='top: 10px; height: 60px'>over</div>\
             <label id=label style='top: 100px'><input type=checkbox id=agree><span>agree</span></label>\
             <div id=chooser style='top: 160px'><span id=look style='display: block; height: 40px'>\
             choose</span><input type=file id=box></div>\
             <div id=host style='top: 220px'></div>\
             <button id=icon style='top: 280px'><svg id=glyph width=20 height=20><rect width=20\
             height=20 /></svg></button>\
             <iframe id=frame src='/one' style='top: 340px'></iframe>\
             <button id=passes style='top: 420px; pointer-events: none'>passes</button>\
             <script>window.heard = [];\
             for (const kind of ['mousedown', 'click'])\
             addEventListener(kind, (event) => heard.push(kind + ' ' + event.target.id));\
             host.attachShadow({mode: 'closed'}).innerHTML =\
             '<button style=\"width: 200px; height: 40px\">inside</button>';</script>",
        ),
        "/asks" => named(
            "Asks",
            "<button id=delete>delete</button><script>window.answers = [];\
             document.getElementById('delete').onclick = () => {\
             answers.push(confirm('Delete it?'));\
             if (answers.at(-1)) answers.push(confirm('Delete it?')); }</script>",
        ),
        "/form" => named(
            "Form",
            "<h1>Sign up</h1><form onsubmit=\"event.preventDefault(); sent.textContent = 'sent ' +\
             mail.value + ' ' + agree.checked + ' ' + size.value\">\
             <label>Mail<input id=mail value='old@entered'></label>\
             <label for=pass>Password</label><input id=pass type=password value='entered-secret'>\
             <label><input type=checkbox id=agree>I agree</label>\
             <label>Size<select id=size><option>entered-small<option>large</select></label>\
             <textarea aria-label=Note>entered-note</textarea>\
             <button disabled>Not yet</button><button data-testid=send>Send</button></form>\
             <button hidden>unseen</button><p role=status id=sent></p>\
             <script>window.keys = []; window.inputs = 0;\
             addEventListener('keydown', (event) => keys.push(event.key));\
             mail.addEventListener('input', () => inputs++)</script>",
        ),
        "/throws" => named(
            "Throws",
            "<script>const innermostOne = (text) => { throw new Error(text) };\
             const theCaller = (text) => innermostOne(text);\
             for (const text of ['short one', 'long one ' + 'x'.repeat(1000)])\
             setTimeout(() => theCaller(text))</script>",
        ),
        "/popup" | "/one" | "/two" | "/second" => named(path, path),
        "/items" | "/pressed-old" | "/pressed-new" => html("[]"),
        _ => None,
    }
}

impl Site {
    fn start() -> Site {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let recorded = hits.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let hits = recorded.clone();
                thread::spawn(move || answer(stream, port, &hits));
            }
        });
        Site { port, hits }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn hits(&self, path: &str) -> Vec<Hit> {
        let hits = lock(&self.hits);
        hits.iter()
            .filter(|hit| hit.path == path)
            .cloned()
            .collect()
    }
}

fn answer(stream: TcpStream, port: u16, hits: &Mutex<Vec<Hit>>) -> Option<()> {
    let mut lines = BufReader::new(&stream)
        .lines()
        .map_while(std::io::Result::ok);
    let path = lines.next()?.split(' ').nth(1)?.to_owned();
    let mut cookie = None;
    for line in lines.take_while(|line| !line.is_empty()) {
        if let Some((name, value)) = line.split_once(": ")
            && name.eq_ignore_ascii_case("cookie")
        {
            cookie = Some(value.to_owned());
        }
    }
    lock(hits).push(Hit {
        path: path.clone(),
        cookie,
    });
    if path == "/late-broken" {
        thread::sleep(Duration::from_millis(1_000));
        return None;
    }
    if path == "/broken" {
        return None;
    }
    let (status, page) = match page_at(&path, port) {
        Some(page) if path.starts_with("/api/failing") => ("500 Internal Server Error", page),
        Some(page) => ("200 OK", page),
        None => ("404 Not Found", html("")?),
    };
    thread::sleep(page.after);
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         {}Connection: close\r\n\r\n",
        page.kind,
        page.body.len(),
        page.headers
    );
    (&stream).write_all((head + &page.body).as_bytes()).ok()
}

static SAID: Mutex<String> = Mutex::new(String::new());

fn hear(output: &str) {
    let mut said = lock(&SAID);
    said.push_str(output);
    said.push('\n');
}

#[derive(Debug)]
struct Said {
    code: i32,
    json: Value,
}

struct Session {
    repo: PathBuf,
    _directory: Option<TempDir>,
}

impl Session {
    fn in_a_worktree() -> Session {
        let session = Session::without_a_worktree();
        git_init(&session.repo);
        session
    }

    fn without_a_worktree() -> Session {
        let directory = tempfile::tempdir().unwrap();
        Session {
            repo: directory.path().canonicalize().unwrap(),
            _directory: Some(directory),
        }
    }

    fn of_the_root() -> Session {
        Session {
            repo: "/".into(),
            _directory: None,
        }
    }

    fn state(&self) -> PathBuf {
        paths::state_dir(&self.repo).unwrap()
    }

    fn run(&self, arguments: &[&str]) -> Said {
        let output = Command::new(CONTROL)
            .args(arguments)
            .arg(format!("--repo={}", self.repo.display()))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        hear(&text);
        hear(&String::from_utf8_lossy(&output.stderr));
        Said {
            code: output.status.code().unwrap(),
            json: serde_json::from_str(&text).unwrap(),
        }
    }

    fn ask(&self, arguments: &[&str]) -> Value {
        let said = self.run(arguments);
        assert_eq!(said.code, 0, "{arguments:?}: {}", said.json);
        said.json
    }

    fn open(&self, url: &str) -> Value {
        self.open_at(url, "mobile")
    }

    fn open_at(&self, url: &str, viewport: &str) -> Value {
        self.ask(&["open", url, "--viewport", viewport])
    }

    fn evaluate(&self, expression: &str) -> Value {
        self.ask(&["evaluate", expression])["page"]["value"].clone()
    }

    fn status(&self) -> Value {
        self.ask(&["status"])
    }

    fn status_when(&self, what: &str, is_so: impl Fn(&Value) -> bool) -> Value {
        until(LONG, what, || {
            Some(self.status()).filter(|status| is_so(status))
        })
    }

    fn entries(&self, list: &str) -> Vec<Value> {
        let listed = self.ask(&[list, "--limit", "500"]);
        listed["page"][list].as_array().unwrap().clone()
    }

    fn entry_when(&self, list: &str, what: &str, is_it: impl Fn(&Value) -> bool) -> Value {
        until(LONG, what, || {
            self.entries(list)
                .into_iter()
                .rev()
                .find(|entry| is_it(entry))
        })
    }

    fn message(&self, text: &str) -> Value {
        self.entry_when("console", text, |entry| {
            entry["text"].as_str().unwrap().contains(text)
        })
    }

    fn client(&self) -> Client {
        Client::connect(&self.repo)
            .unwrap()
            .expect("a running host")
    }

    fn profiles(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(self.state()).unwrap();
        entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                name.starts_with("profile-")
            })
            .collect()
    }

    fn running(&self) -> Running {
        let host = self
            .profiles()
            .iter()
            .filter_map(|profile| profile.file_name()?.to_str()?.strip_prefix("profile-"))
            .find_map(|pid| pid.parse().ok())
            .expect("a profile named after its host");
        let processes = processes();
        let child_of = |parent: i32| {
            let child = processes.iter().find(|process| process.parent == parent);
            child.expect("a child process").pid
        };
        let guard = child_of(host);
        let browser = child_of(guard);
        assert!([host, guard, browser].iter().all(|pid| *pid > 1));
        Running {
            host,
            guard,
            browser,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = Command::new(CONTROL)
            .arg("close")
            .arg(format!("--repo={}", self.repo.display()))
            .output();
    }
}

struct Process {
    pid: i32,
    parent: i32,
    group: i32,
    command: String,
}

fn processes() -> Vec<Process> {
    let listed = Command::new("ps")
        .args(["-axww", "-o", "pid=,ppid=,pgid=,command="])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let mut number = || words.next()?.parse().ok();
            Some(Process {
                pid: number()?,
                parent: number()?,
                group: number()?,
                command: words.collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

fn kill(pid: i32) {
    // SAFETY: kill accesses no memory of this process; every pid is a child of a host this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
}

fn has_a_process(group: i32) -> bool {
    // SAFETY: killpg with signal 0 only asks whether the group exists.
    unsafe { libc::killpg(group, 0) == 0 }
}

struct Running {
    host: i32,
    guard: i32,
    browser: i32,
}

impl Running {
    fn renderers(&self) -> Vec<i32> {
        processes()
            .into_iter()
            .filter(|process| {
                process.group == self.browser && process.command.contains("--type=renderer")
            })
            .map(|process| process.pid)
            .collect()
    }

    fn left(&self) -> Vec<String> {
        if !has_a_process(self.browser) {
            return Vec::new();
        }
        let mut left = vec![format!("the process group {}", self.browser)];
        let of_the_group = processes()
            .into_iter()
            .filter(|process| process.group == self.browser);
        left.extend(of_the_group.map(|process| process.command));
        left
    }
}

struct Deadline {
    started: Instant,
    limit: Duration,
}

impl Deadline {
    fn from_now(limit: Duration) -> Deadline {
        Deadline {
            started: Instant::now(),
            limit,
        }
    }

    fn sees_the_end_of(&self, left: impl Fn() -> Vec<String>) -> Duration {
        loop {
            let left = left();
            let took = self.started.elapsed();
            assert!(took < self.limit, "after {took:?}, left: {left:?}");
            if left.is_empty() {
                return took;
            }
            thread::sleep(LOOK_AT_PROCESSES);
        }
    }
}

struct Window {
    link: Link,
    view: Option<SessionView>,
    frames: Vec<(FrameMeta, Rgba)>,
    replies: HashMap<u64, Result<Reply>>,
}

impl Window {
    fn open(session: &Session) -> Window {
        let mut window = Window {
            link: Link::open(session.repo.clone(), Arc::new(|| {})),
            view: None,
            frames: Vec::new(),
            replies: HashMap::new(),
        };
        window.until("the first view", |window| window.view.clone());
        window
    }

    fn listen(&mut self) {
        for event in self.link.poll() {
            match event {
                LinkEvent::Session(view) => {
                    hear(&format!("{view:?}"));
                    self.view = Some(*view);
                }
                LinkEvent::Frame(meta, bytes) => {
                    self.link.frame_taken(meta.seq);
                    let picture = decode(meta.format, &bytes).unwrap();
                    self.frames.push((meta, picture));
                }
                LinkEvent::Reply { id, result } => {
                    hear(&format!("{result:?}"));
                    self.replies.insert(id, result);
                }
                LinkEvent::Lost { reason } => panic!("the connection was lost: {reason}"),
                LinkEvent::Connected => {}
            }
        }
    }

    fn until<T>(&mut self, what: &str, mut look: impl FnMut(&mut Window) -> Option<T>) -> T {
        until(LONG, what, || {
            self.listen();
            look(self)
        })
    }

    fn view(&self) -> &SessionView {
        self.view.as_ref().unwrap()
    }

    fn ask(&mut self, request: Request) -> Result<Reply> {
        let what = format!("an answer to {request:?}");
        let id = self.link.request(request);
        self.until(&what, |window| window.replies.remove(&id))
    }

    fn live_picture(
        &mut self,
        what: &str,
        is_it: impl Fn(&FrameMeta, &Rgba) -> bool,
    ) -> (FrameMeta, Rgba) {
        self.until(what, |window| {
            let live = window.view().live;
            let of_now = |meta: &FrameMeta| meta.frozen.is_none() && meta.live == live;
            window
                .frames
                .iter()
                .rev()
                .find(|(meta, picture)| of_now(meta) && is_it(meta, picture))
                .cloned()
        })
    }

    fn freeze(&mut self) -> FrozenFrame {
        match self.ask(Request::Freeze) {
            Ok(Reply::Session(view)) => view.frozen.unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn mark(&mut self, frame: u64, mark: MarkRequest) -> Annotation {
        let request = Request::FeedbackAdd {
            frame,
            mark,
            comment: "ここを直す".into(),
        };
        match self.ask(request) {
            Ok(Reply::Annotation(annotation)) => *annotation,
            other => panic!("{other:?}"),
        }
    }

    fn press(&mut self, live: u64, place: (f64, f64)) -> [Result<Reply>; 2] {
        self.press_counted(live, place, 1)
    }

    fn press_counted(&mut self, live: u64, (x, y): (f64, f64), count: u32) -> [Result<Reply>; 2] {
        let (button, held, mods) = (Button::Left, Vec::new(), Mods::default());
        let press = InputEvent::Press {
            x,
            y,
            button,
            count,
            held: held.clone(),
            mods,
        };
        let release = InputEvent::Release {
            x,
            y,
            button,
            count,
            held,
            mods,
        };
        [press, release].map(|event| self.ask(Request::Input { live, event }))
    }
}

fn is_like(colour: [u8; 3], wanted: [u8; 3]) -> bool {
    let near = |(a, b): (u8, u8)| a.abs_diff(b) <= COLOUR_TOLERANCE;
    colour.into_iter().zip(wanted).all(near)
}

fn shows_at(picture: &Rgba, (x, y): (f64, f64), wanted: [u8; 3]) -> bool {
    let is_inside = x < f64::from(picture.width) && y < f64::from(picture.height);
    is_inside && is_like(colour_at(picture, x, y), wanted)
}

fn colour_at(picture: &Rgba, x: f64, y: f64) -> [u8; 3] {
    let (x, y) = (x as usize, y as usize);
    let at = (y * picture.width as usize + x) * 4;
    picture.pixels[at..at + 3].try_into().unwrap()
}

fn assert_shows(picture: &Rgba, scale: f64, rect: CssRect, wanted: [u8; 3]) {
    let inset = 2.0;
    let (left, top) = (rect.x, rect.y);
    let (right, bottom) = (rect.x + rect.width, rect.y + rect.height);
    let middle = ((left + right) / 2.0, (top + bottom) / 2.0);
    let places = |distance: f64| {
        [
            (left + distance, middle.1),
            (right - distance, middle.1),
            (middle.0, top + distance),
            (middle.0, bottom - distance),
        ]
    };
    let at = |(x, y): (f64, f64)| colour_at(picture, x * scale, y * scale);
    for place in places(inset) {
        assert!(is_like(at(place), wanted), "{place:?}: {:?}", at(place));
    }
    for place in places(-inset) {
        assert!(!is_like(at(place), wanted), "outside at {place:?}");
    }
}

fn picture_in(path: &Path) -> Rgba {
    decode(ImageFormat::Png, &fs::read(path).unwrap()).unwrap()
}

fn centre_of(element: &Value) -> (f64, f64) {
    let side = |name: &str| element["rect"][name].as_f64().unwrap();
    (
        side("x") + side("width") / 2.0,
        side("y") + side("height") / 2.0,
    )
}

fn error_code(said: &Said) -> &str {
    said.json["error"]["code"].as_str().unwrap()
}

fn assert_no_content_of_the_local_file(text: &str) {
    let content = fs::read_to_string(LOCAL_FILE).unwrap();
    for (index, line) in content.lines().enumerate() {
        if line.len() <= 8 {
            continue;
        }
        let escaped = json!(line).to_string();
        let escaped = escaped.trim_matches('"');
        assert!(
            !text.contains(line) && !text.contains(escaped),
            "line {} of {LOCAL_FILE} is in the output",
            index + 1
        );
    }
}

fn loads(world: &World) {
    let url = world.site.url("/");
    let opened = world.shared.open(&url);
    assert_eq!(opened["result"]["load"]["state"], "loaded");
    assert_eq!(opened["page"]["url"], *url);
    let status = world.shared.status_when("the title", |status| {
        status["page"]["title"] == "Web Preview fixture"
    });
    assert_eq!(status["result"]["phase"]["state"], "ready");
    assert_eq!(status["result"]["viewport"]["width"], 390);
}

fn clicks(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    let mut window = Window::open(session);
    for (path, button, css_width) in [("/", "#save", 390.0), ("/wide.html", "#far", 1200.0)] {
        window.frames.clear();
        session.open(&world.site.url(path));
        window.live_picture("a frame of the page's own width", |meta, _| {
            (meta.css_width - css_width).abs() < 5.0
        });
        session.ask(&["click", "--selector", button]);
        let found = session.ask(&["inspect", "--selector", button]);
        let (x, y) = centre_of(&found["page"]["element"]);
        session.ask(&["click", "--at", &format!("{x},{y}")]);
        assert_eq!(
            session.evaluate("window.presses"),
            json!([[x as i64, y as i64], [x as i64, y as i64]]),
            "{path}"
        );
    }
}

fn copies(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/copy"));
    let mut window = Window::open(session);
    window.live_picture("a live picture", |_, _| true);
    let mut press = |command: &str| {
        let live = window.view().live;
        let event = InputEvent::Key {
            key: "c".into(),
            code: "KeyC".into(),
            key_code: 67,
            text: None,
            command: Some(command.into()),
            mods: Mods {
                meta: true,
                ..Mods::default()
            },
        };
        window.ask(Request::Input { live, event }).unwrap()
    };
    let copied = |text: &str| Reply::Copied(text.into());
    session.evaluate("here.focus(), here.select()");
    assert_eq!(press("copy"), copied("from the page"));
    assert_eq!(press("cut"), copied("from the page"));
    assert_eq!(session.evaluate("here.value"), "");
    press("undo");
    assert_eq!(session.evaluate("here.value"), "from the page");
    press("redo");
    assert_eq!(session.evaluate("here.value"), "");
    session.evaluate("secret.focus(), secret.select()");
    assert_eq!(press("copy"), copied(""));
    session.evaluate("secret.blur(), getSelection().selectAllChildren(text)");
    assert_eq!(press("copy"), copied("a paragraph"));
    session.ask(&["click", "--at", "50,250"]);
    assert_eq!(press("copy"), copied("from the frame"));
}

fn chooses_options(world: &World) {
    let session = &world.shared;
    for viewport in ["desktop", "mobile"] {
        session.open_at(&world.site.url("/select"), viewport);
        let mut window = Window::open(session);
        window.live_picture("a live picture", |_, _| true);
        let mut press_key = |key: &str, key_code: u32| {
            let live = window.view().live;
            let event = InputEvent::Key {
                key: key.into(),
                code: key.into(),
                key_code,
                text: None,
                command: None,
                mods: Mods::default(),
            };
            window.ask(Request::Input { live, event }).unwrap();
        };
        let click = |at: &str| session.ask(&["click", "--at", at]);
        let heard = || session.evaluate("heard.splice(0)");
        click("50,15");
        assert_eq!(session.evaluate("one.value"), "red");
        click("50,58");
        assert_eq!(heard(), json!([]), "a disabled option");
        click("50,80");
        assert_eq!(heard(), json!(["input green", "change green"]));
        click("50,15");
        press_key("ArrowDown", 40);
        press_key("Enter", 13);
        assert_eq!(heard(), json!(["input blue", "change blue"]));
        press_key("ArrowDown", 40);
        press_key("Home", 36);
        press_key("Escape", 27);
        assert_eq!(heard(), json!([]));
        assert_eq!(session.evaluate("one.value"), "blue");
        click("50,15");
        click("250,200");
        assert_eq!(
            session.evaluate("document.documentElement.children.length"),
            2
        );
        click("50,315");
        click("50,358");
        until(LONG, "the choice in the frame", || {
            Some(heard()).filter(|heard| *heard == json!(["frame second"]))
        });
    }
}

fn names_a_download(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    session.evaluate(
        "Object.assign(document.createElement('a'), {href: '/inner?file', download: 'f'}).click()",
    );
    let note = session.message("止めました");
    assert!(note["text"].as_str().unwrap().contains("/inner?file"));
}

fn leaves_a_busy_page(world: &World) {
    let session = Session::in_a_worktree();
    session.open(&world.site.url("/"));
    session.evaluate("void setTimeout(() => { for (;;); }, 50)");
    thread::sleep(LOOK_AT_PROCESSES * 3);
    let page = session.open(&world.site.url("/inner"));
    assert_eq!(page["page"]["title"], "Inner");
    session.message("ブラウザを再起動して開き直しました");
    session.ask(&["close"]);
}

fn follows_the_title(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    session.evaluate("document.title = '3 件の通知'");
    session.status_when("the new title", |status| {
        status["page"]["title"] == "3 件の通知"
    });
}

fn clicks_on_parts(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/parts"));
    for id in ["tall", "wide", "lines"] {
        session.ask(&["click", "--selector", &format!("#{id}")]);
        assert_eq!(session.evaluate("window.clicked"), id);
    }
    let refused = session.run(&["click", "--at", "5000,20"]);
    assert_eq!(error_code(&refused), "not_found");
    assert_eq!(session.evaluate("window.clicked"), "lines");
}

fn freezes_beside_a_promise(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    let mut window = Window::open(session);
    window.live_picture("a live picture", |_, _| true);
    let pending = session.run(&["evaluate", "new Promise(() => {})"]);
    assert_eq!(error_code(&pending), "outcome_unknown");
    window.freeze();
    window.ask(Request::Unfreeze).unwrap();
}

fn types(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    session.ask(&["type", "日本語", "--selector", "#name"]);
    let typed = session.evaluate("document.getElementById('name').value");
    assert_eq!(typed, "日本語");
}

fn seq_of(session: &Session, path: &str) -> String {
    let is_it = |entry: &Value| {
        entry["url"].as_str().unwrap().ends_with(path) && !entry["status"].is_null()
    };
    let entry = session.entry_when("network", path, is_it);
    entry["seq"].to_string()
}

/// The page reads none of these bodies, as one that only looks at the status.
fn reads_bodies(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/traffic"));
    for path in ["/api/failing", "/api/long", "/api/picture"] {
        let status = if path == "/api/failing" { 500 } else { 200 };
        assert_eq!(session.evaluate(&format!("ask('{path}')")), status);
    }
    assert_eq!(session.evaluate("askTheFrame()"), "true 500");

    for path in ["/api/failing", "/api/failing?frame"] {
        let read = session.ask(&["response", &seq_of(session, path)]);
        let body: Value = serde_json::from_str(read["page"]["body"].as_str().unwrap()).unwrap();
        assert_eq!(body["error"], "在庫サービスが応答しません", "{path}");
        assert_eq!(
            (&body["session"], &body["path"]),
            (&json!("[非表示]"), &json!(path))
        );
        assert_eq!(read["result"]["redacted"], true);
        assert_eq!(read["result"]["status"], 500);
        assert_eq!(read["result"]["finished"], false);
    }
    let long = session.ask(&["response", &seq_of(session, "/api/long")]);
    assert_eq!(long["page"]["body"].as_str().unwrap().len(), 65_536);
    assert_eq!(
        (&long["result"]["cut"], &long["result"]["bytes"]),
        (&json!(true), &json!(100_000))
    );
    let picture = session.ask(&["response", &seq_of(session, "/api/picture")]);
    assert_eq!(picture["page"]["body"], Value::Null);
    assert_eq!(
        (&picture["result"]["text"], &picture["result"]["bytes"]),
        (&json!(false), &json!(3))
    );

    let failing = seq_of(session, "/api/failing");
    let request = Request::ResponseBody {
        seq: failing.parse().unwrap(),
    };
    let mut window = Window::open(session);
    window.freeze();
    let Ok(Reply::ResponseBody(read)) = window.ask(request.clone()) else {
        panic!("no body beside a frozen page");
    };
    assert!(read.text.unwrap().contains("在庫サービス"));
    window.ask(Request::Unfreeze).unwrap();

    session.open(&world.site.url("/"));
    let gone = session.run(&["response", &failing]);
    assert_eq!(error_code(&gone), "not_found", "{}", gone.json);
    assert!(
        gone.json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("もう一度")
    );
    let unknown = session.run(&["response", "999999"]);
    assert_eq!(error_code(&unknown), "not_found");
    assert!(window.ask(request).is_err());
}

fn imitates_connections(world: &World) {
    let session = &Session::in_a_worktree();
    let url = world.site.url("/traffic");
    let opened = session.open(&url);
    assert_eq!(opened["result"]["connection"], "online");
    let mut window = Window::open(session);
    let ask = "ask('/api/failing')";

    let set = session.ask(&["connection", "offline"]);
    assert_eq!(set["result"]["connection"], "offline");
    window.until("the connection in the window", |window| {
        (window.view().connection == Connection::Offline).then_some(())
    });
    assert_eq!(session.evaluate("navigator.onLine"), false);
    assert_eq!(session.evaluate(ask), "failed");
    assert_eq!(session.evaluate("askTheFrame()"), "false failed");
    let failed = session.entry_when("network", "the request without a connection", |entry| {
        entry["failure"] == "net::ERR_INTERNET_DISCONNECTED"
    });
    let unread = session.run(&["response", &failed["seq"].to_string()]);
    assert_eq!(error_code(&unread), "not_found");

    let hits = world.site.hits("/traffic").len();
    let refused = session.run(&["open", &url]);
    assert_eq!((refused.code, error_code(&refused)), (5, "load_failed"));
    assert_eq!(world.site.hits("/traffic").len(), hits);

    kill(session.running().browser);
    session.status_when("the end of the browser", |status| {
        status["result"]["phase"]["state"] == "crashed"
    });
    let refused = session.run(&["open", &url]);
    assert_eq!(refused.code, 5, "{}", refused.json);
    assert_eq!(session.status()["result"]["connection"], "offline");

    let connection = Connection::Online;
    window.ask(Request::SetConnection { connection }).unwrap();
    session.open(&url);
    assert_eq!(session.evaluate(ask), 500);
    assert_eq!(session.evaluate("askTheFrame()"), "true 500");

    session.ask(&["connection", "3g"]);
    let took = "(async () => { const began = performance.now(); await ask('/api/failing');\
                return performance.now() - began; })()";
    let slow = session.evaluate(took).as_f64().unwrap();
    assert!((1_900.0..10_000.0).contains(&slow), "{slow} ms");
    let (opener, popup) = opened_by_a_click(session, "#open");
    let connections = |status: &Value| -> Vec<Value> {
        let tabs = status["result"]["tabs"].as_array().unwrap().iter();
        tabs.map(|tab| tab["connection"].clone()).collect()
    };
    assert_eq!(connections(&session.status()), ["3g", "3g"]);
    let loaded = "performance.getEntriesByType('navigation')[0].duration";
    let slow = session.evaluate(loaded).as_f64().unwrap();
    assert!(slow > 1_900.0, "the popup loaded in {slow} ms");
    session.ask(&["connection", "online", "--tab", &popup]);
    session.ask(&["tab", "new"]);
    assert_eq!(connections(&session.status()), ["3g", "online", "online"]);
    session.ask(&["connection", "online", "--tab", &opener]);
    let quick = session.ask(&["evaluate", took, "--tab", &opener]);
    assert!(quick["page"]["value"].as_f64().unwrap() < 1_900.0);
}

fn tells_an_appearance(world: &World) {
    let session = &Session::in_a_worktree();
    let url = world.site.url("/conditions");
    let opened = session.open(&url);
    let untouched = json!({"colors": "auto", "motion": "auto"});
    assert_eq!(opened["result"]["appearance"], untouched);
    let of_the_browser = session.evaluate("conditions()");
    let of_the_page = |script: &str| session.evaluate(script).as_str().unwrap().to_owned();
    let place = (300.0, 700.0);
    let colour = || {
        let taken = session.ask(&["screenshot"]);
        let picture = picture_in(Path::new(taken["result"]["path"].as_str().unwrap()));
        colour_at(&picture, place.0, place.1)
    };

    session.ask(&["appearance", "--colors", "light", "--motion", "full"]);
    assert_eq!(of_the_page("conditions()"), "light/full");
    assert!(is_like(colour(), RED));
    session.open(&url);
    assert_eq!(of_the_page("first"), "light/full");
    let mut window = Window::open(session);
    window.live_picture("the light page", |_, picture| shows_at(picture, place, RED));

    let set = session.ask(&["appearance", "--colors", "dark"]);
    let dark = json!({"colors": "dark", "motion": "full"});
    assert_eq!(set["result"]["appearance"], dark);
    window.live_picture("the dark page", |_, picture| shows_at(picture, place, BLUE));
    assert_eq!(window.view().appearance.colors, Colors::Dark);
    assert_eq!(session.evaluate("heard"), json!(["dark/full"]));
    assert!(of_the_page("ofTheFrame()").ends_with(" dark/full"));
    assert!(is_like(colour(), BLUE));

    session.ask(&["appearance", "--motion", "reduced"]);
    assert_eq!(of_the_page("conditions()"), "dark/less");
    assert_eq!(
        of_the_page("ofTheFrame()").split(' ').nth(1),
        Some("dark/less")
    );

    // From the start of the next document, and of its frame, also in another process.
    session.open(&url.replace("127.0.0.1", "localhost"));
    assert_eq!(of_the_page("first"), "dark/less");
    session.open(&url);
    assert_eq!(of_the_page("first"), "dark/less");
    assert_eq!(of_the_page("ofTheFrame()"), "dark/less dark/less");

    let (opener, popup) = opened_by_a_click(session, "#open");
    assert_eq!(of_the_page("first"), "dark/less");
    session.ask(&["appearance", "--colors", "light", "--tab", &popup]);
    session.ask(&["tab", "new"]);
    let status = session.status();
    let tabs = status["result"]["tabs"].as_array().unwrap().iter();
    let colours: Vec<&Value> = tabs.map(|tab| &tab["appearance"]["colors"]).collect();
    assert_eq!(colours, ["dark", "light", "auto"]);
    session.ask(&["tab", "select", &opener]);

    kill(session.running().browser);
    session.status_when("the end of the browser", |status| {
        status["result"]["phase"]["state"] == "crashed"
    });
    session.open(&url);
    assert_eq!(of_the_page("first"), "dark/less");

    // An annotation belongs to what it was made on.
    window.until("the restarted page in the window", |window| {
        let view = window.view();
        (view.tab.to_string() == opener && view.load == Load::Loaded).then_some(())
    });
    let frame = window.freeze();
    assert_eq!(
        frame.appearance,
        Appearance {
            colors: Colors::Dark,
            motion: Motion::Reduced,
        }
    );
    let held = session.run(&["appearance", "--colors", "light"]);
    assert_eq!(error_code(&held), "conflict");
    let target = Target::Selector("#open".into());
    let mark = window.mark(frame.id, MarkRequest::Element(target));
    let name = mark.id.to_string();
    let seen = vec![mark.seen()];
    window.ask(Request::FeedbackHand { seen }).unwrap();
    window.ask(Request::Unfreeze).unwrap();
    let handed = session.ask(&["feedback", "wait", "--timeout-secs", "10"]);
    let command = "appearance --colors dark --motion reduced";
    assert!(handed["page"]["prompt"].as_str().unwrap().contains(command));
    session.ask(&["feedback", "start", &name]);
    session.ask(&["appearance", "--colors", "light"]);
    let elsewhere = session.run(&["feedback", "done", &name, "濃くした"]);
    assert_eq!(error_code(&elsewhere), "conflict");
    let told = elsewhere.json["error"]["message"].as_str().unwrap();
    assert!(told.contains(command), "{told}");
    session.ask(&command.split(' ').collect::<Vec<_>>());
    let done = session.ask(&["feedback", "done", &name, "濃くした"]);
    let after = &done["result"]["annotation"]["after"]["picture"]["path"];
    let after = picture_in(Path::new(after.as_str().unwrap()));
    assert!(shows_at(&after, place, BLUE));

    session.ask(&["appearance", "--colors", "auto", "--motion", "auto"]);
    assert_eq!(session.evaluate("conditions()"), of_the_browser);
}

fn uploads(world: &World) {
    let session = &world.shared;
    let pictures = temporary();
    let [a, b] = [("a.png", 3), ("日本 語.png", 5)].map(|(name, side)| {
        let picture = Rgba {
            width: side,
            height: side,
            pixels: vec![255; (side * side * 4) as usize],
        };
        let path = pictures.path().join(name);
        fs::write(&path, encode_png(&picture).unwrap()).unwrap();
        path
    });
    let [a_text, b_text] = [&a, &b].map(|path| path.to_str().unwrap());
    session.open(&world.site.url("/upload"));
    let mut window = Window::open(session);
    window.live_picture("the drop zone", |_, picture| {
        shows_at(picture, (100.0, 160.0), RED)
    });
    let took = |expected: Value| {
        until(LONG, &format!("{expected} in the page"), || {
            (session.evaluate("taken") == expected).then_some(())
        });
        session.evaluate("taken.splice(0)");
    };
    let chooser_is = |open: bool| {
        session.status_when("the file chooser", |status| {
            status["result"]["file_chooser"].is_null() != open
        });
    };

    session.ask(&["upload", a_text, "--selector", "#one"]);
    took(json!([["one", "a.png", 3]]));
    for refused in [
        ["upload", a_text, b_text, "--selector=#one"].as_slice(),
        &["upload", a_text, "--selector=#pick"],
    ] {
        assert_eq!(error_code(&session.run(refused)), "invalid_request");
    }

    session.ask(&["click", "--selector", "#pick"]);
    chooser_is(true);
    session.ask(&["upload", a_text, b_text]);
    took(json!([["pick", "a.png", 3], ["pick", "日本 語.png", 5]]));
    chooser_is(false);

    let live = window.view().live;
    for (way, place) in [("one", (60.0, 40.0)), ("pick", (100.0, 100.0))] {
        assert_eq!(
            window.press(live, place),
            [Ok(Reply::Done), Ok(Reply::Done)]
        );
        let chooser = window.until("the file chooser of the window", |window| {
            window.view().file_chooser
        });
        assert!(chooser.is_for_the_window);
        assert_eq!(chooser.multiple, way == "pick");
        let to = UploadTo::Chooser(chooser.id);
        let files = vec![b.clone()];
        assert_eq!(window.ask(Request::Upload { to, files }), Ok(Reply::Done));
        took(json!([[way, "日本 語.png", 5]]));
        window.until("the end of the file chooser", |window| {
            window.view().file_chooser.is_none().then_some(())
        });
    }

    for (way, (x, y)) in [("zone", (100.0, 160.0)), ("native", (60.0, 220.0))] {
        let files = vec![a.clone(), b.clone()];
        let event = InputEvent::Drop { x, y, files };
        assert_eq!(window.ask(Request::Input { live, event }), Ok(Reply::Done));
        took(json!([[way, "a.png", 3], [way, "日本 語.png", 5]]));
    }
}

fn chooser_counts(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    let picture = picture.to_str().unwrap();
    session.open(&world.site.url("/choosers"));
    let mut seen = Vec::new();
    for (before, after) in [(true, false), (false, true)] {
        session.evaluate(&format!("one.value = '', one.multiple = {before}, 0"));
        session.ask(&["click", "--selector", "#one"]);
        waits_for_a_chooser(session, true);
        session.evaluate(&format!("one.multiple = {after}, 0"));
        let said = session.run(&["upload", picture, picture]);
        seen.push((said.code, session.evaluate("one.files.length")));
    }
    assert_eq!(seen, [(2, json!(0)), (0, json!(2))]);
}

fn chooser_of_one_window(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/upload"));
    let mut windows = [Window::open(session), Window::open(session)];
    for window in &mut windows {
        window.live_picture("the drop zone", |_, picture| {
            shows_at(picture, (100.0, 160.0), RED)
        });
    }
    for opener in [0, 1, 0] {
        let live = windows[opener].view().live;
        for pressed in windows[opener].press(live, (100.0, 100.0)) {
            pressed.unwrap();
        }
        let choosers = windows
            .each_mut()
            .map(|window| window.until("the file chooser", |window| window.view().file_chooser));
        let is_for = choosers.map(|chooser| chooser.is_for_the_window);
        assert_eq!(is_for, [opener == 0, opener == 1]);
        let id = choosers[0].id;
        windows[opener].ask(Request::DismissChooser { id }).unwrap();
        for window in &mut windows {
            window.until("the end of the file chooser", |window| {
                window.view().file_chooser.is_none().then_some(())
            });
        }
    }
}

fn drops_on_an_input(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/upload"));
    let mut window = Window::open(session);
    window.live_picture("the drop zone", |_, picture| {
        shows_at(picture, (100.0, 160.0), RED)
    });
    let live = window.view().live;
    let (x, y, files) = (60.0, 40.0, vec![picture.clone(), picture.clone()]);
    let event = InputEvent::Drop { x, y, files };
    let dropped = window.ask(Request::Input { live, event });
    assert_eq!(dropped.unwrap_err().code, ErrorCode::InvalidRequest);
    assert_eq!(session.evaluate("one.files.length"), 0);

    session.ask(&["click", "--selector", "#one"]);
    waits_for_a_chooser(session, true);
    let (x, y, files) = (60.0, 40.0, vec![picture]);
    let event = InputEvent::Drop { x, y, files };
    assert_eq!(window.ask(Request::Input { live, event }), Ok(Reply::Done));
    assert_eq!(session.evaluate("one.files.length"), 1);
    waits_for_a_chooser(session, false);
}

fn drops_on_another_site(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/another-site"));
    let mut window = Window::open(session);
    window.live_picture("the file input of the other site", |_, picture| {
        shows_at(picture, (200.0, 40.0), RED)
    });
    let live = window.view().live;
    let mut drop = |files: Vec<PathBuf>| {
        let (x, y) = (60.0, 40.0);
        let event = InputEvent::Drop { x, y, files };
        window.ask(Request::Input { live, event })
    };
    assert_eq!(drop(vec![picture.clone()]), Ok(Reply::Done));
    session.message("took 1");
    let refused = drop(vec![picture.clone(), picture]);
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidRequest);
}

fn drop_at(window: &mut Window, (x, y): (f64, f64), files: Vec<PathBuf>) -> Result<Reply> {
    let live = window.view().live;
    let event = InputEvent::Drop { x, y, files };
    window.ask(Request::Input { live, event })
}

fn drops_on_xhtml(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/xhtml"));
    let mut window = Window::open(session);
    window.live_picture("the file input", |_, picture| {
        shows_at(picture, (200.0, 40.0), RED)
    });
    let two = vec![picture.clone(), picture];
    let refused = drop_at(&mut window, (60.0, 40.0), two);
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidRequest);
}

fn drops_that_the_page_takes(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/upload"));
    let mut window = Window::open(session);
    window.live_picture("the drop zone", |_, picture| {
        shows_at(picture, (100.0, 160.0), RED)
    });
    session.ask(&["click", "--selector", "#one"]);
    waits_for_a_chooser(session, true);
    let mut drop = || drop_at(&mut window, (60.0, 40.0), vec![picture.clone()]);
    session.evaluate("one.ondrop = (event) => event.preventDefault(), 0");
    assert_eq!(drop(), Ok(Reply::Done));
    assert_eq!(session.evaluate("one.files.length"), 0);
    assert!(has_an_open_chooser(session));
    session.evaluate("one.ondrop = null, 0");
    for _ in 0..2 {
        assert_eq!(drop(), Ok(Reply::Done));
        assert_eq!(session.evaluate("one.files.length"), 1);
        waits_for_a_chooser(session, false);
        session.ask(&["click", "--selector", "#one"]);
        waits_for_a_chooser(session, true);
    }
}

fn gives_after_a_frame(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    for drops in [false, true] {
        session.open(&world.site.url("/busy-site"));
        let mut window = Window::open(session);
        window.live_picture("the file input of the other site", |_, picture| {
            shows_at(picture, (200.0, 40.0), RED)
        });
        session.ask(&["click", "--at", "60,40"]);
        waits_for_a_chooser(session, true);
        let seen = session.status()["result"]["console_seq"].as_u64();
        let files = vec![picture.clone()];
        let given = window.link.request(if drops {
            let (live, x, y) = (window.view().live, 60.0, 40.0);
            let event = InputEvent::Drop { x, y, files };
            Request::Input { live, event }
        } else {
            let to = UploadTo::OpenChooser;
            Request::Upload { to, files }
        });
        session.entry_when("console", "the busy frame", |entry| {
            entry["seq"].as_u64() > seen && entry["text"] == "busy with the picture"
        });
        session.evaluate("document.querySelector('iframe').remove(), 0");
        session.ask(&["upload", picture.to_str().unwrap(), "--selector", "#own"]);
        assert_eq!(session.evaluate("own.files.length"), 1);
        let given = window.until("the end of what was given first", |window| {
            window.replies.remove(&given)
        });
        assert_eq!(given.unwrap_err().code, ErrorCode::OutcomeUnknown);
    }
}

fn give_to_the_chooser(session: &Session, window: &mut Window, drops: bool, picture: &Path) -> u64 {
    window.live_picture("the file input", |_, picture| {
        shows_at(picture, (200.0, 40.0), RED)
    });
    session.ask(&["click", "--at", "60,40"]);
    waits_for_a_chooser(session, true);
    let files = vec![picture.to_owned()];
    window.link.request(if drops {
        let (live, x, y) = (window.view().live, 60.0, 40.0);
        let event = InputEvent::Drop { x, y, files };
        Request::Input { live, event }
    } else {
        let to = UploadTo::OpenChooser;
        Request::Upload { to, files }
    })
}

fn gives_after_a_move(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    let port = world.site.port;
    let mut failed = Vec::new();
    for (path, drops) in [
        ("/busy", false),
        ("/busy", true),
        ("/busy-site", false),
        ("/busy-site", true),
        ("/busy-later-site", true),
    ] {
        session.open(&world.site.url(path));
        let mut window = Window::open(session);
        let seen = session.status()["result"]["console_seq"].as_u64();
        let given = give_to_the_chooser(session, &mut window, drops, &picture);
        session.entry_when("console", "the busy page", |entry| {
            entry["seq"].as_u64() > seen && entry["text"] == "busy with the picture"
        });
        window.listen();
        assert!(!window.replies.contains_key(&given), "{path} {drops}");
        let input = if path == "/busy" {
            session.open(&format!("http://localhost:{port}/choosers"));
            "#one"
        } else {
            let next = format!("http://nested.localhost:{port}/one");
            session.evaluate(&format!(
                "document.querySelector('iframe').src = '{next}', 0"
            ));
            "#own"
        };
        let next = session.run(&["upload", picture.to_str().unwrap(), "--selector", input]);
        if next.code != 0 {
            failed.push((path, drops, next.json));
        }
        session.run(&["close"]);
    }
    assert!(failed.is_empty(), "{failed:?}");
}

fn gives_after_a_frame_that_ends_itself(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    for drops in [false, true] {
        session.open(&world.site.url("/own-frame"));
        let mut window = Window::open(session);
        let given = give_to_the_chooser(session, &mut window, drops, &picture);
        let given = window.until("the end of what was given first", |window| {
            window.replies.remove(&given)
        });
        assert_eq!(session.evaluate("taken"), 1);
        assert_eq!(given, Ok(Reply::Done), "{drops}");
        session.ask(&["upload", picture.to_str().unwrap(), "--selector", "#own"]);
        assert_eq!(session.evaluate("own.files.length"), 1);
    }
}

fn drops_that_empty_the_input(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/upload"));
    let mut window = Window::open(session);
    window.live_picture("the drop zone", |_, picture| {
        shows_at(picture, (100.0, 160.0), RED)
    });
    for (handler, stays) in [
        (
            "one.ondrop = (event) => { event.preventDefault(); one.files = new DataTransfer().files }",
            true,
        ),
        (
            "one.ondrop = (event) => { event.preventDefault(); const own = new DataTransfer(); own.items.add(new File(['x'], 'own.png')); one.files = own.files }",
            true,
        ),
        (
            "one.ondrop = (event) => { event.preventDefault(); one.files = event.dataTransfer.files }",
            false,
        ),
        (
            "one.ondrop = null, one.value = '', one.onchange = () => { one.value = '' }",
            false,
        ),
    ] {
        session.ask(&["click", "--selector", "#one"]);
        waits_for_a_chooser(session, true);
        session.evaluate(&format!("{handler}, 0"));
        let dropped = drop_at(&mut window, (60.0, 40.0), vec![picture.clone()]);
        assert_eq!(dropped, Ok(Reply::Done));
        assert_eq!(has_an_open_chooser(session), stays, "{handler}");
    }
}

fn drops_that_nothing_takes(world: &World) {
    let session = &world.shared;
    let outside = temporary();
    let inside = session.repo.join("dropped.png");
    let picture = picture_file(&outside);
    fs::copy(&picture, &inside).unwrap();
    for picture in [picture, inside] {
        let url = world.site.url("/upload");
        session.open(&url);
        let mut window = Window::open(session);
        window.live_picture("the drop zone", |_, picture| {
            shows_at(picture, (100.0, 160.0), RED)
        });
        session.evaluate("window.stays = true");
        let _ = drop_at(&mut window, (300.0, 600.0), vec![picture]);
        thread::sleep(Duration::from_millis(500));
        assert_eq!(session.status()["page"]["url"], *url);
        assert_eq!(session.evaluate("window.stays === true"), true);
    }
}

fn drops_that_fill_the_input(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/upload"));
    let mut window = Window::open(session);
    window.live_picture("the drop zone", |_, picture| {
        shows_at(picture, (100.0, 160.0), RED)
    });
    session.ask(&["click", "--selector", "#one"]);
    waits_for_a_chooser(session, true);
    let mut drop = || drop_at(&mut window, (100.0, 160.0), vec![picture.clone()]);
    assert_eq!(drop(), Ok(Reply::Done));
    assert!(has_an_open_chooser(session));
    session.evaluate(
        "zone.ondrop = (event) => { event.preventDefault(); one.files = event.dataTransfer.files }, 0",
    );
    assert_eq!(drop(), Ok(Reply::Done));
    assert_eq!(session.evaluate("one.files.length"), 1);
    assert!(!has_an_open_chooser(session));
}

fn chooser_of_a_double_click(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/upload"));
    let mut window = Window::open(session);
    window.live_picture("the drop zone", |_, picture| {
        shows_at(picture, (100.0, 160.0), RED)
    });
    let live = window.view().live;
    for place in [(60.0, 40.0), (100.0, 100.0)] {
        let mut seen = Vec::new();
        for count in 1..=2 {
            for done in window.press_counted(live, place, count) {
                done.unwrap();
            }
            thread::sleep(Duration::from_millis(200));
            window.listen();
            seen.push(window.view().file_chooser.unwrap().id);
        }
        assert_eq!(seen[0], seen[1], "{place:?}");
        let (to, files) = (UploadTo::Chooser(seen[0]), vec![picture.clone()]);
        assert_eq!(window.ask(Request::Upload { to, files }), Ok(Reply::Done));
        window.until("the end of the file chooser", |window| {
            window.view().file_chooser.is_none().then_some(())
        });
    }
    session.evaluate(
        "window.opened = [], pick.onclick = () => {\
           const input = document.createElement('input');\
           input.type = 'file';\
           const place = opened.push(0) - 1;\
           input.onchange = () => { opened[place] = input.files.length };\
           input.click();\
         }, 0",
    );
    session.ask(&["click", "--selector", "#pick", "--count", "2"]);
    until(LONG, "both clicks", || {
        (session.evaluate("opened.length") == 2).then_some(())
    });
    waits_for_a_chooser(session, true);
    thread::sleep(Duration::from_millis(200));
    session.ask(&["upload", picture.to_str().unwrap()]);
    assert_eq!(session.evaluate("opened"), json!([1, 0]));
}

fn drops_beside_the_elements(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/blank"));
    let mut window = Window::open(session);
    window.live_picture("the blank page", |_, picture| {
        shows_at(picture, (200.0, 200.0), WHITE)
    });
    let live = window.view().live;
    let (x, y, files) = (200.0, 500.0, vec![picture.clone(), picture]);
    let event = InputEvent::Drop { x, y, files };
    assert_eq!(window.ask(Request::Input { live, event }), Ok(Reply::Done));
    assert_eq!(session.evaluate("taken"), 2);
}

fn picture_file(directory: &TempDir) -> PathBuf {
    let picture = Rgba {
        width: 3,
        height: 3,
        pixels: vec![255; 36],
    };
    let path = directory.path().join("a.png");
    fs::write(&path, encode_png(&picture).unwrap()).unwrap();
    path
}

fn has_an_open_chooser(session: &Session) -> bool {
    !session.status()["result"]["file_chooser"].is_null()
}

fn waits_for_a_chooser(session: &Session, open: bool) {
    let what = format!("a file chooser that is open: {open}");
    until(LONG, &what, || {
        (has_an_open_chooser(session) == open).then_some(())
    });
}

fn drops(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    session.open(&world.site.url("/drops"));
    let mut window = Window::open(session);
    window.live_picture("the drop zones", |_, picture| {
        shows_at(picture, (100.0, 40.0), RED)
    });
    let live = window.view().live;
    let mut drop_at = |y: f64, file: &Path| {
        let (x, files) = (100.0, vec![file.to_owned()]);
        let event = InputEvent::Drop { x, y, files };
        window.ask(Request::Input { live, event })
    };
    let folder = drop_at(40.0, directory.path());
    let from_the_folder = session.evaluate("taken.splice(0)");
    let mut taken = Vec::new();
    for y in [40.0, 100.0, 160.0] {
        assert_eq!(drop_at(y, &picture), Ok(Reply::Done));
        taken.push(session.evaluate("taken.splice(0)"));
    }
    assert_eq!(
        taken,
        [
            json!([["copy", 1]]),
            json!([["move", 1]]),
            json!([["link", 1]])
        ]
    );
    assert_eq!(from_the_folder, json!([]));
    assert_eq!(folder.unwrap_err().code, ErrorCode::InvalidRequest);
}

fn chooser_ends(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    let picture = picture.to_str().unwrap();
    session.open(&world.site.url("/choosers"));
    session.ask(&["click", "--selector", "#one"]);
    waits_for_a_chooser(session, true);
    session.evaluate("history.pushState(null, '', '/choosers?next'), 0");
    session.status_when("the next address", |status| {
        let url = status["page"]["url"].as_str().unwrap();
        url.ends_with("?next")
    });
    session.ask(&["upload", picture]);
    assert_eq!(session.evaluate("one.files.length"), 1);
    waits_for_a_chooser(session, false);

    for end in [
        "frame.contentWindow.location.replace('/chooser'), 0",
        "frame.remove(), 0",
    ] {
        session.evaluate("new Promise((is) => { const look = () => frame.contentDocument.querySelector('input') ? is(0) : setTimeout(look, 10); look(); })");
        session.evaluate("pick(), 0");
        waits_for_a_chooser(session, true);
        session.evaluate(end);
        waits_for_a_chooser(session, false);
        assert_eq!(error_code(&session.run(&["upload", picture])), "not_found");
    }
}

fn chooser_stays(world: &World) {
    let session = &world.shared;
    let directory = temporary();
    let picture = picture_file(&directory);
    let picture = picture.to_str().unwrap();
    session.open(&world.site.url("/choosers"));
    let open_one = || {
        session.ask(&["click", "--selector", "#one"]);
        waits_for_a_chooser(session, true);
    };
    open_one();
    session.ask(&["upload", picture, "--selector", "#one"]);
    waits_for_a_chooser(session, false);

    open_one();
    session.evaluate("one.type = 'text', 0");
    let refused = session.run(&["upload", picture]);
    assert_eq!(error_code(&refused), "invalid_request");
    assert!(has_an_open_chooser(session));
    session.evaluate("one.type = 'file', 0");
    session.ask(&["upload", picture]);
    assert_eq!(session.evaluate("one.files.length"), 1);
    waits_for_a_chooser(session, false);

    session.ask(&["upload", "Cargo.toml", "--selector", "#one"]);
    assert_eq!(session.evaluate("one.files[0].name"), "Cargo.toml");
}

fn reports(world: &World) {
    let session = &world.shared;
    let url = world.site.url("/");
    session.open(&url);
    let error = session.message("the fixture reports an error");
    let line = INDEX
        .lines()
        .position(|line| line.contains("console.error("));
    assert_eq!(error["level"], "error");
    assert_eq!(error["url"], *url);
    assert_eq!(error["line"], line.unwrap() + 1);
    let failed = session.entry_when("network", "the failed request", |entry| {
        entry["url"] == *world.site.url("/broken") && !entry["failure"].is_null()
    });
    let cause = failed["failure"].as_str().unwrap();
    assert!(cause.contains("net::ERR_EMPTY_RESPONSE"), "{cause}");
    assert_eq!(failed["method"], "GET");
    let served = session.entry_when("network", "the served request", |entry| {
        entry["url"] == *world.site.url("/items") && !entry["duration_ms"].is_null()
    });
    assert_eq!(served["status"], 200);
}

fn waits_for_a_condition(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/waits"));
    let mut window = Window::open(session);
    let waits = [
        "click",
        "--selector=#slow",
        "--until-selector=#toast",
        "--timeout-secs=20",
    ];
    thread::scope(|scope| {
        let waiting = scope.spawn(|| session.run(&waits));
        until(LONG, "the click", || {
            (session.evaluate("clicks") == 1).then_some(())
        });
        let live = window.view().live;
        let pressed = window.press(live, (50.0, 220.0));
        assert_eq!(pressed, [Ok(Reply::Done), Ok(Reply::Done)]);
        assert_eq!(session.evaluate("window.pressed"), true);
        assert!(!waiting.is_finished());
        window.freeze();
        let said = waiting.join().unwrap();
        assert_eq!((said.code, error_code(&said)), (6, "condition_unmet"));
        let waited = &said.json["result"]["wait"];
        assert_eq!(waited["state"], "interrupted");
        assert_eq!(waited["reason"], "conflict");
        window.ask(Request::Unfreeze).unwrap();
    });

    session.open(&world.site.url("/waits"));
    let said = session.ask(&waits);
    assert_eq!(said["result"]["wait"]["state"], "matched");
    assert_eq!(said["result"]["wait"]["met_before_action"], false);
    assert!(said["result"]["wait"]["elapsed_ms"].as_u64().unwrap() > 10_000);
    assert_eq!(session.evaluate("clicks"), 1);
    let gone = [
        "wait",
        "--selector=#toast",
        "--state=gone",
        "--timeout-secs=1",
    ];
    assert_eq!(session.run(&gone).code, 1);

    let moved = ["click", "--selector=#moves", "--until-url-path=/moved"];
    assert_eq!(session.ask(&moved)["result"]["wait"]["state"], "matched");

    session.open(&world.site.url("/waits"));
    let popup = [
        "click",
        "--selector=#opens",
        "--until-selector=#toast",
        "--timeout-secs=2",
    ];
    let opener = session.status()["result"]["tab"].clone();
    let said = session.run(&popup);
    assert_eq!((said.code, error_code(&said)), (6, "condition_unmet"));
    assert_eq!(said.json["result"]["action"], "acknowledged");
    assert_eq!(said.json["result"]["tab"], opener);
    let shown = session.status_when("the popup", |status| status["result"]["tab"] != opener);
    session.ask(&["tab", "close", &shown["result"]["tab"].to_string()]);
    assert_eq!(session.evaluate("clicks"), 1);
}

fn counts_what_follows(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/fails"));
    session.ask(&["click", "--selector=#begin"]);
    let waits = [
        "click",
        "--selector=#waits",
        "--until-selector=#done",
        "--report",
    ];
    let said = session.ask(&waits);
    let observed = &said["result"]["observed"];
    assert_eq!(observed["until"], "condition_met");
    assert_eq!(observed["failed_requests_so_far"], 1, "{said}");
    let failed = &said["page"]["network"][0];
    assert_eq!(failed["url"], *world.site.url("/late-broken"));
    let said = session.ask(&["click", "--selector=#aborts", "--until-selector=#left"]);
    let observed = &said["result"]["observed"];
    assert_eq!(observed["failed_requests_so_far"], 0, "{said}");
    assert_eq!(observed["aborted_requests"], 1, "{said}");
}

fn judges_a_load_by_itself(world: &World) {
    let session = &world.shared;
    let url = world.site.url("/fixable");
    session.open(&url);
    session.message("still broken");
    let errors = |said: &Value| said["result"]["observed"]["errors_so_far"].clone();
    assert_ne!(errors(&session.ask(&["reload"])), 0);
    session.evaluate("sessionStorage.isFixed = 'yes'");
    let said = session.ask(&["reload"]);
    assert_eq!(said["result"]["load"]["state"], "loaded");
    assert_eq!(
        (errors(&said), &said["result"]["observed"]["until"]),
        (json!(0), &json!("loaded"))
    );
    let said = session.open(&url);
    assert_eq!(errors(&said), 0);
    assert_eq!(said["result"]["observed"]["failed_requests_so_far"], 0);
}

fn refuses_covered_clicks(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/covers"));
    let said = session.run(&["click", "--selector=#under"]);
    assert_eq!((said.code, error_code(&said)), (1, "covered"));
    assert_eq!(said.json["page"]["hit_target"]["selector"], "#over");
    assert_eq!(session.evaluate("heard.length"), 0);
    for (selector, hit) in [
        ("#label", "target"),
        ("#agree", "target"),
        ("#look", "target"),
        ("#box", "target"),
        ("#host", "target"),
        ("#icon", "target"),
        ("#glyph", "target"),
        ("#frame", "target"),
        ("#passes", "unknown"),
    ] {
        let said = session.ask(&["click", "--selector", selector]);
        assert_eq!(said["result"]["hit"], hit, "{selector}");
    }
    let pressed = session.evaluate("heard.filter((what) => what.startsWith('mousedown')).length");
    assert_eq!(pressed, 8);
}

fn accepts_a_confirm(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/asks"));
    let said = session.ask(&["click", "--selector=#delete"]);
    let dialog = json!({"kind": "confirm", "message": "Delete it?", "accepted": false});
    assert_eq!(said["page"]["dialogs"], json!([dialog]));
    let accepting = |message: &str| {
        session.ask(&["click", "--selector=#delete", "--accept-dialog", message]);
        session.evaluate("answers.splice(0)")
    };
    session.evaluate("answers.splice(0)");
    assert_eq!(accepting("Delete"), json!([false]));
    assert_eq!(accepting("Delete it?"), json!([true, false]));
}

fn presses_and_clears(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/form"));
    session.evaluate("window.isTheSame = true");
    session.ask(&["type", "new@site", "--selector=#mail", "--clear"]);
    assert_eq!(session.evaluate("mail.value"), "new@site");
    assert_eq!(session.evaluate("inputs"), 1);
    assert_eq!(session.evaluate("pass.value"), "entered-secret");
    let said = session.ask(&["viewport", "desktop"]);
    assert_eq!(said["result"]["viewport"]["width"], 1280);
    assert_eq!(
        session.evaluate("mail.value + isTheSame + innerWidth"),
        "new@sitetrue1280"
    );
    session.ask(&["press", "Escape"]);
    session.ask(&["press", "Backspace"]);
    session.ask(&["press", "a"]);
    assert_eq!(
        session.evaluate("keys"),
        json!(["Escape", "Backspace", "a"])
    );
    assert_eq!(session.evaluate("mail.value"), "new@sita");
    session.ask(&["press", "Tab"]);
    assert_eq!(session.evaluate("document.activeElement.id"), "pass");
    session.ask(&["type", "", "--selector=#mail", "--clear"]);
    assert_eq!(session.evaluate("mail.value"), "");
    let said = session.run(&["type", "a", "--selector=#agree", "--clear"]);
    assert_eq!((said.code, error_code(&said)), (1, "not_found"));
    let mut window = Window::open(session);
    window.freeze();
    for line in [["press", "Escape"], ["viewport", "mobile"]] {
        assert_eq!(error_code(&session.run(&line)), "conflict", "{line:?}");
    }
    assert_eq!(error_code(&session.run(&["reload"])), "conflict");
    window.ask(Request::Unfreeze).unwrap();
}

fn outlines_a_form(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/form"));
    let said = session.ask(&["outline"]);
    let text = said.to_string();
    assert!(!text.contains("entered"), "{text}");
    assert!(!text.contains("unseen") && !text.contains('<'), "{text}");
    assert_eq!(said["result"]["truncated"], false);
    let elements = said["page"]["elements"].as_array().unwrap().clone();
    let named = |name: &str| {
        let found = elements.iter().find(|element| element["name"] == name);
        found.unwrap_or_else(|| panic!("{name}: {text}"))
    };
    let selector_of = |name: &str| named(name)["selector"].as_str().unwrap();
    assert_eq!(named("Sign up")["level"], 1);
    assert_eq!(named("Not yet")["disabled"], true);
    assert_eq!(named("Password")["filled"], true);
    assert_eq!(named("I agree")["checked"], false);
    assert_eq!(named("Size")["role"], "combobox");
    assert_eq!(named("Note")["role"], "textbox");
    session.ask(&[
        "type",
        "me@site",
        "--clear",
        "--selector",
        selector_of("Mail"),
    ]);
    session.ask(&["click", "--selector", selector_of("I agree")]);
    let send = [
        "click",
        "--selector",
        selector_of("Send"),
        "--until-selector=#sent:not(:empty)",
    ];
    session.ask(&send);
    assert_eq!(
        session.evaluate("sent.textContent"),
        "sent me@site true entered-small"
    );
    let few = session.ask(&["outline", "--within=form", "--limit=2"]);
    assert_eq!(
        (&few["result"]["count"], &few["result"]["truncated"]),
        (&json!(2), &json!(true))
    );
    let said = session.run(&["outline", "--within=#nothing"]);
    assert_eq!(error_code(&said), "not_found");
}

fn names_the_callers_of_an_exception(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/throws"));
    for text in ["short one", "long one"] {
        let entry = session.message(text);
        let told = entry["text"].as_str().unwrap();
        assert!(
            told.contains("innermostOne") && told.contains("theCaller"),
            "{told}"
        );
    }
}

fn hides_secrets(world: &World) {
    let session = &world.shared;
    let mut window = Window::open(session);
    session.open(&world.site.url("/"));
    session.open(&world.site.url("/secrets"));
    session.message("secrets are logged");
    let cookies = world.site.hits("/items");
    assert!(cookies.iter().any(|hit| {
        let cookie = hit.cookie.as_deref();
        cookie.is_some_and(|cookie| cookie.contains(COOKIE_SECRET))
    }));
    let hidden = |name: &str| {
        session.message(&format!("（機密の可能性があるため非表示: {name}）"));
    };
    hidden("authorization");
    hidden("cookie");
    session.entries("network");
    for request in [
        Request::Console {
            filter: Default::default(),
        },
        Request::Network {
            filter: Default::default(),
        },
    ] {
        window.ask(request).unwrap();
    }
    let said = lock(&SAID);
    for secret in LOGGED_SECRETS.iter().chain([&COOKIE_SECRET]) {
        assert!(!said.contains(secret), "{secret}");
    }
}

fn screenshots(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    let shot = session.ask(&["screenshot"]);
    let size = |shot: &Value| {
        let side = |name: &str| shot["result"][name].as_u64().unwrap();
        (side("width"), side("height"))
    };
    let picture = |shot: &Value| {
        let picture = picture_in(Path::new(shot["result"]["path"].as_str().unwrap()));
        let sides = (u64::from(picture.width), u64::from(picture.height));
        assert_eq!(sides, size(shot));
        picture
    };
    assert_eq!(size(&shot), (780, 1688));
    let save = CssRect {
        x: 40.0,
        y: 60.0,
        width: 120.0,
        height: 40.0,
    };
    assert_shows(&picture(&shot), 2.0, save, RED);

    session.open(&world.site.url("/wide.html"));
    let full = session.ask(&["screenshot", "--full-page"]);
    assert_eq!(size(&full), (983, 8192));
    let full = picture(&full);
    let scale = f64::from(full.height) / 10_000.0;
    for y in [9_810.0, 9_900.0, 9_990.0] {
        for x in [10.0, 600.0, 1_190.0] {
            let colour = colour_at(&full, x * scale, y * scale);
            assert!(is_like(colour, BLUE), "{x},{y}: {colour:?}");
        }
    }
    assert!(is_like(
        colour_at(&full, 600.0 * scale, 9_790.0 * scale),
        WHITE
    ));
}

fn screenshots_of_a_moving_page(world: &World) {
    let session = &world.shared;
    for full_page in [false, true] {
        for _ in 0..5 {
            session.open(&world.site.url("/"));
            session.evaluate("void (location.href = '/inner')");
            let started = Instant::now();
            let mut arguments = vec!["screenshot"];
            arguments.extend(full_page.then_some("--full-page"));
            session.ask(&arguments);
            assert!(started.elapsed() < Duration::from_secs(5));
        }
    }
}

fn path_in<'a>(value: &'a Value, name: &str) -> &'a Path {
    Path::new(value[name].as_str().unwrap())
}

fn is_h264(path: &Path) -> bool {
    let bytes = fs::read(path).unwrap();
    bytes.windows(4).any(|kind| kind == b"avc1")
}

fn seconds_of_mp4(path: &Path) -> f64 {
    let bytes = fs::read(path).unwrap();
    let at = bytes.windows(4).position(|kind| kind == b"mvhd").unwrap() + 4;
    let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    assert_eq!(bytes[at], 0, "the version of the header");
    f64::from(number(at + 16)) / f64::from(number(at + 12))
}

fn record_the_animation(session: &Session) -> Value {
    session.ask(&["record", "start"]);
    assert_eq!(session.status()["result"]["recording"], "running");
    session.ask(&["note", "clear"]);
    session.ask(&["note", "add", "箱が右へ動く", "--selector", "#box"]);
    session.ask(&["click", "--at", "200,300"]);
    session.evaluate("start()");
    until(LONG, "the end of the animation", || {
        (session.evaluate("window.isOver === true") == true).then_some(())
    });
    thread::sleep(Duration::from_millis(1_000));
    session.ask(&["note", "clear"]);
    session.ask(&["record", "stop", "--annotated", "--stills", "3"])["result"].clone()
}

fn records_with_notes(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/animation"));
    let result = record_the_animation(session);
    assert_eq!(
        (&result["width"], &result["height"]),
        (&json!(390), &json!(844))
    );
    assert_eq!(result["ended"], "stopped");
    assert!(is_h264(path_in(&result, "path")));
    assert!(is_h264(path_in(&result, "annotated_path")));
    let seconds = result["duration_ms"].as_f64().unwrap() / 1_000.0;
    for video in ["path", "annotated_path"] {
        let written = seconds_of_mp4(path_in(&result, video));
        assert!((written - seconds).abs() < 0.1, "{written} of {seconds}");
    }

    let plain = Movie::open(path_in(&result, "mov_path")).unwrap();
    let annotated = Movie::open(path_in(&result, "annotated_mov_path")).unwrap();
    assert!(plain.frames() >= 5, "{}", plain.frames());
    assert_eq!(plain.end_ms(), annotated.end_ms());
    assert_eq!(annotated.size().0, 390);
    assert!(annotated.size().1 > 844);
    let last = |movie: &Movie| {
        let (_, jpeg) = movie.frame(movie.frames() - 1).unwrap();
        decode(ImageFormat::Jpeg, &jpeg).unwrap()
    };
    assert!(is_like(colour_at(&last(&plain), 200.0, 400.0), GREEN));
    assert!(is_like(colour_at(&last(&annotated), 200.0, 400.0), GREEN));
    let first = plain.frame(0).unwrap().1;
    let first = decode(ImageFormat::Jpeg, &first).unwrap();
    assert!(is_like(colour_at(&first, 200.0, 400.0), WHITE));
    assert_eq!(session.status()["result"]["recording"], Value::Null);
    session.ask(&["note", "clear"]);
}

fn annotated_screenshot(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    session.ask(&["note", "add", "保存ボタン", "--selector", "#save"]);
    let result = session.ask(&["screenshot", "--annotated"])["result"].clone();
    let plain = picture_in(path_in(&result, "path"));
    let annotated = picture_in(path_in(&result, "annotated_path"));
    assert_eq!((plain.width, plain.height), (780, 1688));
    assert_eq!(annotated.width, 780);
    assert!(annotated.height > 1688);
    session.open(&world.site.url("/spoofed"));
    session.ask(&["note", "clear"]);
    session.ask(&["note", "add", "目印", "--selector", "#mark"]);
    let spoofed = session.ask(&["screenshot", "--annotated"])["result"].clone();
    let spoofed = picture_in(path_in(&spoofed, "annotated_path"));
    assert!(is_like(colour_at(&spoofed, 200.0, 198.0), [190, 18, 60]));
    let on_the_edge = (2.0 * 100.0, 2.0 * 99.0);
    let changed = |picture: &Rgba| colour_at(picture, on_the_edge.0, on_the_edge.1);
    assert_ne!(changed(&plain), changed(&annotated));
    session.open(&world.site.url("/tall"));
    let elsewhere = session.ask(&["screenshot", "--annotated"]);
    assert_eq!(elsewhere["result"]["notes_without_box"], json!([1]));
    session.ask(&["note", "clear"]);
    let refused = session.run(&["screenshot", "--annotated"]);
    assert_eq!(error_code(&refused), "not_found");
}

fn boxes_and_scrolls(world: &World) {
    let session = &world.shared;
    for (page, viewport, scrolls) in [
        ("/tall", "390x844", "scrollTo"),
        ("/tall", "801x600", "scrollTo"),
        ("/list", "700x600", "list.scrollTo"),
    ] {
        session.open_at(&world.site.url(page), viewport);
        session.evaluate(&format!("{scrolls}(0, 40)"));
        session.ask(&["note", "clear"]);
        session.ask(&["note", "add", "目印", "--selector", "#mark"]);
        session.ask(&["record", "start"]);
        thread::sleep(Duration::from_millis(300));
        session.evaluate(&format!("{scrolls}(0, 90)"));
        thread::sleep(Duration::from_millis(300));
        session.evaluate(&format!("{scrolls}(0, 40)"));
        thread::sleep(Duration::from_millis(300));
        let out = session.repo.join(format!("{viewport}.mov"));
        let line = [
            "record",
            "stop",
            "--annotated",
            "--out",
            out.to_str().unwrap(),
        ];
        let result = session.ask(&line)["result"].clone();
        let story = path_in(&result, "mov_path").with_file_name("annotations.json");
        let story: Value = serde_json::from_slice(&fs::read(story).unwrap()).unwrap();
        let boxed: Vec<bool> = story["scenes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|scene| !scene["notes"][0]["rect"].is_null())
            .collect();
        assert_eq!(boxed, [true, false, true], "{viewport}: {story}");
    }
    session.ask(&["note", "clear"]);
}

fn story_beside(result: &Value) -> Value {
    let story = path_in(result, "mov_path").with_file_name("annotations.json");
    serde_json::from_slice(&fs::read(story).unwrap()).unwrap()
}

fn keeps_the_box_on_a_busy_page(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/turning"));
    session.ask(&["note", "clear"]);
    session.ask(&["record", "start"]);
    session.ask(&["note", "add", "目印", "--selector", "#mark"]);
    thread::sleep(Duration::from_millis(700));
    session.evaluate("scrollTo(0, 300)");
    thread::sleep(Duration::from_millis(1_300));
    let out = session.repo.join("busy.mov");
    let result = session.ask(&["record", "stop", "--out", out.to_str().unwrap()])["result"].clone();
    let story = story_beside(&result);
    let end = result["duration_ms"].as_u64().unwrap();
    let scenes = story["scenes"].as_array().unwrap();
    let start = |scene: &Value| scene["at_ms"].as_u64().unwrap();
    let ends = scenes.iter().skip(1).map(start).chain([end]);
    let boxed: u64 = scenes
        .iter()
        .zip(ends)
        .filter(|(scene, _)| scene["notes"][0]["rect"].is_object())
        .map(|(scene, end)| end - start(scene))
        .sum();
    println!(
        "e2e:   {boxed} of {end} ms with a box, {} frames",
        result["frames"]
    );
    assert!(boxed * 10 > end * 8, "{story}");
    session.ask(&["note", "clear"]);
}

fn records_a_large_page(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/wide.html"));
    session.ask(&["record", "start"]);
    let wide = session.repo.join("wide.mov");
    let result = session.ask(&["record", "stop", "--out", wide.to_str().unwrap()]);
    assert_eq!(result["result"]["width"], 390);
    session.open_at(&world.site.url("/"), "3840x2160");
    session.ask(&["record", "start"]);
    let out = session.repo.join("large.mov");
    let result = session.ask(&["record", "stop", "--out", out.to_str().unwrap()]);
    assert_eq!(result["result"]["width"], 3840);
    assert_eq!(Movie::open(&out).unwrap().size(), (3840, 2160));
}

fn compares(world: &World) {
    let session = &world.shared;
    let mut movies = Vec::new();
    for _ in ["before", "after"] {
        session.open(&world.site.url("/animation"));
        let result = record_the_animation(session);
        movies.push(result["mov_path"].as_str().unwrap().to_owned());
    }
    session.ask(&["note", "clear"]);
    let out = session.repo.join("both.mp4");
    let arguments = [
        "compare",
        &movies[0],
        &movies[1],
        "--out",
        out.to_str().unwrap(),
    ];
    let result = session.ask(&arguments)["result"].clone();
    assert!(is_h264(&out));
    assert_eq!(result["width"], 390 + 16 + 390);
}

fn live_frames(world: &World) {
    let session = &world.shared;
    session.open_at(&world.site.url("/"), "desktop");
    let mut window = Window::open(session);
    let resized = |window: &mut Window, request: Request, (width, height): (u32, u32)| {
        window.frames.clear();
        match window.ask(request) {
            Ok(Reply::Session(view)) => {
                assert_eq!((view.viewport.width, view.viewport.height), (width, height));
            }
            other => panic!("{other:?}"),
        }
        let what = format!("a live frame of {width}×{height}");
        window.live_picture(&what, |_, picture| {
            (picture.width, picture.height) == (width, height)
        });
    };
    let viewport = Viewport::MOBILE;
    resized(&mut window, Request::SetViewport { viewport }, (390, 844));
    let both = Request::Resize {
        width: Some(600),
        height: Some(700),
    };
    resized(&mut window, both, (600, 700));
    let one = Request::Resize {
        width: None,
        height: Some(500),
    };
    resized(&mut window, one, (600, 500));
}

fn picks(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    let is_ready = |entries: Vec<Value>| {
        let ready = |entry: &Value| entry["text"] == "the inner frame is ready";
        let opened = |entry: &Value| entry["text"] == "the fixture reports an error";
        entries.iter().rposition(ready) > entries.iter().rposition(opened)
    };
    until(LONG, "the inner frame", || {
        is_ready(session.entries("console")).then_some(())
    });
    let mut window = Window::open(session);
    let frame = window.freeze();
    let picture = picture_in(&frame.path);
    assert_eq!((picture.width, picture.height), (780, 1688));
    let scale = f64::from(picture.width) / frame.css_width;
    let save = CssRect {
        x: 40.0,
        y: 60.0,
        width: 120.0,
        height: 40.0,
    };
    let inside = CssRect {
        x: 75.0,
        y: 255.0,
        width: 90.0,
        height: 70.0,
    };
    for (selector, rect, colour) in [("#save", save, RED), ("#other >>> #inside", inside, BLUE)] {
        let point = Target::Point {
            x: rect.x + rect.width / 3.0,
            y: rect.y + rect.height / 3.0,
        };
        let annotation = window.mark(frame.id, MarkRequest::Element(point));
        let Mark::Element(element) = annotation.mark else {
            panic!("a region");
        };
        assert_eq!(element.selector, selector);
        let sides = |rect: CssRect| [rect.x, rect.y, rect.width, rect.height];
        for (found, wanted) in sides(element.rect).into_iter().zip(sides(rect)) {
            assert!(
                (found - wanted).abs() < 0.5,
                "{selector}: {:?}",
                element.rect
            );
        }
        assert_shows(&picture, scale, element.rect, colour);
    }
    let listed = session.ask(&["feedback", "list", "--prompt"]);
    let prompt = listed["page"]["prompt"].as_str().unwrap();
    for part in ["#save", "#other >>> #inside", "ここを直す"] {
        assert!(prompt.contains(part), "{part}: {prompt}");
    }
    let shown = listed["result"]["prompt"]["screenshots"][0]
        .as_str()
        .unwrap();
    assert!(prompt.contains(shown) && Path::new(shown).is_absolute());
    let annotated = picture_in(Path::new(shown));
    assert_eq!((annotated.width, annotated.height), (780, 1688));
    assert_ne!(annotated, picture);
    window.ask(Request::FeedbackClear).unwrap();
    window.ask(Request::Unfreeze).unwrap();
}

fn reviews(_: &World) {
    let session = &Session::in_a_worktree();
    let page = session.repo.join("page.html");
    let write = |colour: &str| {
        let body = format!(
            "<div style='height: 3000px'></div><div id=late style='position: absolute;\
             left: 40px; top: 1500px; width: 200px; height: 100px; background: {colour}'></div>"
        );
        fs::write(&page, document("Review", &body)).unwrap();
    };
    write("rgb(220, 30, 30)");
    session.open(&file_url(&page));
    session.evaluate("scrollTo(0, 1200)");
    let mut window = Window::open(session);
    let frame = window.freeze();
    let scrolled = frame.scroll.unwrap();
    assert_eq!(scrolled, (0.0, 1200.0));
    let point = Target::Point { x: 100.0, y: 350.0 };
    let mark = window.mark(frame.id, MarkRequest::Element(point));
    let (id, name) = (mark.id, mark.id.to_string());

    let handed = thread::scope(|scope| {
        let wait = scope.spawn(|| session.ask(&["feedback", "wait", "--timeout-secs", "60"]));
        window.until("an agent that waits", |window| {
            (window.view().agent_waits == Some(true)).then_some(())
        });
        assert!(!wait.is_finished(), "what is not handed over ends no wait");
        let seen = vec![mark.seen()];
        window.ask(Request::FeedbackHand { seen }).unwrap();
        window.ask(Request::Unfreeze).unwrap();
        wait.join().unwrap()
    });
    assert_eq!(handed["result"]["why"], "handed");
    assert!(
        handed["page"]["prompt"]
            .as_str()
            .unwrap()
            .contains("ここを直す")
    );

    let early = session.run(&["feedback", "done", &name, "読まずに報告"]);
    assert_eq!((early.code, error_code(&early)), (1, "conflict"));
    session.ask(&["feedback", "start", &name]);
    write("rgb(20, 90, 200)");
    session.ask(&["viewport", "desktop"]);
    session.ask(&["reload"]);
    let another_size = session.run(&["feedback", "done", &name, "青にした"]);
    assert_eq!(error_code(&another_size), "conflict");
    session.ask(&["viewport", "mobile"]);
    session.evaluate("scrollTo(0, 0)");
    session.ask(&["feedback", "done", &name, "青にした"]);
    assert_eq!(session.evaluate("scrollY"), json!(1200));

    let Ok(Reply::Feedback(feedback)) = window.ask(Request::FeedbackList) else {
        panic!("no list");
    };
    let reported = feedback.annotations[0].clone();
    let after = reported.review.after.as_ref().unwrap();
    let place = (100.0 * 2.0, 350.0 * 2.0);
    let (before, now) = (picture_in(&frame.path), picture_in(&after.frame.path));
    assert_eq!((before.width, before.height), (now.width, now.height));
    assert!(shows_at(&before, place, RED) && shows_at(&now, place, BLUE));

    let text = "もう少し濃く".to_owned();
    window.ask(Request::FeedbackReply { id, text }).unwrap();
    let again = session.ask(&["feedback", "wait", "--timeout-secs", "60"]);
    let prompt = again["page"]["prompt"].as_str().unwrap();
    assert!(prompt.contains("もう少し濃く") && prompt.contains("青にした"));
    session.ask(&["feedback", "start", &name]);
    session.ask(&["feedback", "done", &name, "濃くした", "--no-picture"]);
    let late = window.ask(Request::FeedbackAccept {
        seen: reported.seen(),
    });
    assert_eq!(late.unwrap_err().code, ErrorCode::Conflict);
    let Ok(Reply::Feedback(feedback)) = window.ask(Request::FeedbackList) else {
        panic!("no list");
    };
    let seen = feedback.annotations[0].seen();
    window.ask(Request::FeedbackAccept { seen }).unwrap();
    let ended = session.ask(&["feedback", "wait", "--timeout-secs", "60"]);
    assert_eq!(ended["result"]["why"], "accepted");
}

fn raised_page(session: &Session) -> PathBuf {
    let page = session.repo.join("page.html");
    let body = "<div style='height: 3000px'></div>\
        <div id=near style='position: absolute; left: 40px; top: 60px; width: 200px; \
        height: 100px; background: rgb(20, 90, 200)'></div>\
        <div id=far style='position: absolute; left: 40px; top: 2000px; width: 200px; \
        height: 100px; background: rgb(220, 30, 30)'></div>\
        <div id=gone style='display: none'>x</div>";
    fs::write(&page, document("Raised", body)).unwrap();
    session.open(&file_url(&page));
    page
}

fn annotations_of(window: &mut Window) -> Vec<Annotation> {
    match window.ask(Request::FeedbackList) {
        Ok(Reply::Feedback(feedback)) => feedback.annotations,
        other => panic!("{other:?}"),
    }
}

fn decide(window: &mut Window, seen: Seen, decision: Decision, words: &str) -> Result<Reply> {
    window.ask(Request::FeedbackDecide {
        seen,
        decision,
        words: words.into(),
    })
}

fn raises(_: &World) {
    let session = &Session::in_a_worktree();
    raised_page(session);
    session.evaluate("scrollTo(0, 300)");
    let add = |text: &str, selector: &str| {
        session.ask(&["feedback", "add", text, "--selector", selector])["result"].clone()
    };
    let far = add("赤が強すぎます", "#far");
    assert_eq!(
        session.evaluate("scrollY"),
        300,
        "the page stays where it was"
    );
    assert_eq!(far["window"], false);
    let annotation = &far["annotation"];
    assert_eq!(annotation["raised_by"], "agent");
    assert_eq!(annotation["state"], "asked");
    let again = add("赤が強すぎます", "#far");
    assert_eq!(again["was_there"], true);
    assert_eq!(again["annotation"]["id"], annotation["id"]);

    let mut window = Window::open(session);
    let near = add("青が濃すぎます", "#near");
    assert_eq!(near["window"], true);
    let listed = annotations_of(&mut window);
    assert_eq!(listed.len(), 2);
    let picture = picture_in(path_in(&far["picture"], "path"));
    let rect = listed[0].mark.rect();
    let middle = (
        (rect.x + rect.width / 2.0) * 2.0,
        (rect.y + rect.height / 2.0) * 2.0,
    );
    assert!(shows_at(&picture, middle, RED), "{rect:?}");

    let [far, near] = [0, 1].map(|at: usize| listed[at].seen());
    let (far_name, near_name) = (far.id.to_string(), near.id.to_string());
    let early = session.run(&["feedback", "start", &far_name]);
    assert_eq!(error_code(&early), "conflict");
    let handed = thread::scope(|scope| {
        let wait = scope.spawn(|| session.ask(&["feedback", "wait", "--timeout-secs", "60"]));
        window.until("an agent that waits", |window| {
            (window.view().agent_waits == Some(true)).then_some(())
        });
        assert!(!wait.is_finished(), "what is undecided ends no wait");
        decide(&mut window, far, Decision::Fix, "少しだけ").unwrap();
        wait.join().unwrap()
    });
    assert_eq!(handed["result"]["why"], "handed");
    let prompt = handed["page"]["prompt"].as_str().unwrap();
    assert!(prompt.contains("赤が強すぎます") && prompt.contains("少しだけ"));
    assert!(!prompt.contains("青が濃すぎます"), "{prompt}");
    assert!(decide(&mut window, far, Decision::Fix, "").is_ok(), "twice");
    let other = decide(&mut window, far, Decision::Keep, "");
    assert_eq!(other.unwrap_err().code, ErrorCode::Conflict);
    session.ask(&["feedback", "start", &far_name]);
    session.ask(&["feedback", "done", &far_name, "薄くしました"]);
    let reported = annotations_of(&mut window)[0].clone();
    assert!(reported.review.after.is_some());
    let seen = reported.seen();
    window.ask(Request::FeedbackAccept { seen }).unwrap();

    decide(&mut window, near, Decision::Keep, "").unwrap();
    let kept = &session.ask(&["feedback", "list"])["result"]["annotations"][1];
    assert_eq!(
        (&kept["state"], &kept["decision"]),
        (&json!("accepted"), &json!("keep"))
    );
    for line in [
        ["feedback", "start", &near_name],
        ["feedback", "withdraw", &near_name],
    ] {
        assert_eq!(error_code(&session.run(&line)), "conflict", "{line:?}");
    }
    let ended = session.ask(&["feedback", "wait", "--timeout-secs", "60"]);
    assert_eq!(ended["result"]["why"], "accepted");

    let ways = session.repo.join("ways.json");
    let way = r##"[{"name": "緑", "css": "#near { background: rgb(20, 140, 60) !important }"}]"##;
    fs::write(&ways, way).unwrap();
    let id = add("緑にもできます", "#near")["annotation"]["id"].to_string();
    let options = format!("--options={}", ways.display());
    session.ask(&["feedback", "ask", &id, "緑にしますか", &options]);
    let offered = annotations_of(&mut window).pop().unwrap();
    assert_eq!(offered.review.offered().len(), 1);
    let trial = Some(Trial {
        annotation: offered.id,
        option: 1,
        values: Vec::new(),
    });
    window.ask(Request::FeedbackTry { trial }).unwrap();
    let on_a_trial = session.run(&["feedback", "add", "別の指摘", "--selector", "#near"]);
    assert_eq!(error_code(&on_a_trial), "conflict", "{}", on_a_trial.json);
    window
        .ask(Request::FeedbackChoose {
            seen: offered.seen(),
            option: Some(1),
            values: Vec::new(),
            words: String::new(),
        })
        .unwrap();
    let started = session.ask(&["feedback", "start", &id]);
    assert_eq!(started["result"]["annotation"]["decision"], "fix");
}

fn raises_only_what_it_sees(_: &World) {
    let session = &Session::in_a_worktree();
    raised_page(session);
    let refused = |target: &[&str]| {
        let line = [&["feedback", "add", "ここ"], target].concat();
        let said = session.run(&line);
        assert_ne!(said.code, 0, "{}", said.json);
        error_code(&said).to_owned()
    };
    assert_eq!(refused(&["--selector", "#none"]), "not_found");
    assert_eq!(refused(&["--selector", "#gone"]), "not_found");
    session.evaluate(
        "void (function turn(n) { near.style.left = n % 200 + 'px'; \
         requestAnimationFrame(() => turn(n + 7)) })(0)",
    );
    assert_eq!(refused(&["--selector", "#near"]), "conflict");
    session.ask(&["reload"]);

    let mut window = Window::open(session);
    let frame = window.freeze();
    assert_eq!(refused(&["--selector", "#near"]), "conflict");
    assert_eq!(annotations_of(&mut window), []);
    let point = Target::Point { x: 100.0, y: 100.0 };
    window.mark(frame.id, MarkRequest::Element(point.clone()));
    window.ask(Request::Unfreeze).unwrap();

    let mut frames = Vec::new();
    for number in 0..10 {
        let text = format!("指摘 {number}");
        let added = session.ask(&["feedback", "add", &text, "--at", "100,100"]);
        frames.push(added["result"]["picture"]["id"].clone());
    }
    frames.dedup();
    assert_eq!(frames.len(), 1, "one picture of one screen");
    assert_eq!(refused(&["--at", "100,100"]), "too_large");
    let frame = window.freeze();
    window.mark(frame.id, MarkRequest::Element(point));
    window.ask(Request::Unfreeze).unwrap();
    let of_the_agent = annotations_of(&mut window)[1].id.to_string();
    session.ask(&["feedback", "withdraw", &of_the_agent]);
    session.ask(&["feedback", "add", "空いた場所", "--at", "100,100"]);
    let of_the_person = annotations_of(&mut window)[0].id.to_string();
    let theirs = session.run(&["feedback", "withdraw", &of_the_person]);
    assert_eq!(error_code(&theirs), "conflict");
    window.ask(Request::FeedbackClear).unwrap();
}

const TWO_WAYS: &str = r##"[
  {"name": "青くする", "css": "#card { background: rgb(20, 90, 200) }"},
  {"name": "広くする",
   "css": "#card { width: calc(200px + var(--more)) } #card:hover { opacity: .5 }",
   "adjust": [{"property": "--more", "label": "幅の追加", "min": 0, "max": 100,
               "step": 10, "unit": "px", "value": 40}]}
]"##;

struct Offering {
    session: Session,
    window: Window,
    page: PathBuf,
    name: String,
}

impl Offering {
    /// A page that allows no style but its own, with one annotation that the agent took up.
    fn begun() -> Offering {
        let session = Session::in_a_worktree();
        let page = session.repo.join("page.html");
        Self::write(&page, "background: rgb(220, 30, 30); width: 200px");
        session.open(&file_url(&page));
        let mut window = Window::open(&session);
        let frame = window.freeze();
        let point = Target::Point { x: 100.0, y: 150.0 };
        let mark = window.mark(frame.id, MarkRequest::Element(point));
        let seen = vec![mark.seen()];
        window.ask(Request::FeedbackHand { seen }).unwrap();
        window.ask(Request::Unfreeze).unwrap();
        let name = mark.id.to_string();
        session.ask(&["feedback", "start", &name]);
        Offering {
            session,
            window,
            page,
            name,
        }
    }

    fn write(page: &Path, style: &str) {
        let body = format!(
            "<!doctype html><meta charset=utf-8><title>Ways</title>\
             <meta name=viewport content='width=device-width, initial-scale=1'>\
             <meta http-equiv=Content-Security-Policy content=\"style-src 'nonce-own'\">\
             <style nonce=own>body {{ margin: 0 }} #card {{ position: absolute; left: 40px; \
             top: 100px; height: 100px; {style} }}</style><div id=card></div>"
        );
        fs::write(page, body).unwrap();
    }

    fn offer(&self, ways: &str) -> Said {
        let file = self.session.repo.join("ways.json");
        fs::write(&file, ways).unwrap();
        let options = format!("--options={}", file.display());
        let question = ["feedback", "ask", &self.name, "どちらにしますか", &options];
        self.session.run(&question)
    }

    fn annotation(&mut self) -> Annotation {
        match self.window.ask(Request::FeedbackList) {
            Ok(Reply::Feedback(feedback)) => feedback.annotations[0].clone(),
            other => panic!("{other:?}"),
        }
    }

    fn try_on(&mut self, option: usize, values: &[f64]) -> Result<Reply> {
        let trial = Some(Trial {
            annotation: self.name.parse().unwrap(),
            option,
            values: values.into(),
        });
        self.window.ask(Request::FeedbackTry { trial })
    }

    fn choose(&mut self, seen: Seen, option: Option<usize>, values: &[f64]) -> Result<Reply> {
        self.window.ask(Request::FeedbackChoose {
            seen,
            option,
            values: values.into(),
            words: "これで".into(),
        })
    }

    fn style(&self, property: &str) -> Value {
        let of_the_card = format!("getComputedStyle(card).getPropertyValue({property:?})");
        self.session.evaluate(&of_the_card)
    }

    fn assert_is_as_written(&self) {
        assert_eq!(self.style("background-color"), "rgb(220, 30, 30)");
        assert_eq!(self.style("width"), "200px");
        assert_eq!(self.session.status()["result"]["trial"], Value::Null);
    }
}

fn offers_ways(_: &World) {
    let mut offering = Offering::begun();
    for (ways, reason) in [
        (
            r##"[{"name": "a", "css": "#none { color: red }"}]"##,
            "一致する要素",
        ),
        (
            r##"[{"name": "a", "css": "#card { width: 200px }"}]"##,
            "何も変わりません",
        ),
        (
            r##"[{"name": "a", "css": "#card { colour: red }"}]"##,
            "読める宣言",
        ),
        (r##"[{"name": "a", "css": "colour red"}]"##, "読める宣言"),
        (
            r##"[{"name": "b", "css": "#card { width: 1px }"},
                 {"name": "a", "css": "#card { width: 9px }",
                  "adjust": [{"property": "--x", "min": 0, "max": 9, "value": 1}]}]"##,
            "案 2「a」: --x",
        ),
    ] {
        let refused = offering.offer(ways);
        assert_eq!(error_code(&refused), "invalid_request", "{}", refused.json);
        let message = refused.json["error"]["message"].as_str().unwrap();
        assert!(message.contains(reason), "{message}");
        assert!(offering.annotation().review.offered().is_empty());
        offering.assert_is_as_written();
    }

    let asked = offering.offer(TWO_WAYS);
    assert_eq!(asked.code, 0, "{}", asked.json);
    let options = &asked.json["result"]["options"];
    let shown = |option: usize| picture_in(path_in(&options[option], "picture"));
    let inside = (100.0 * 2.0, 150.0 * 2.0);
    let beside = (260.0 * 2.0, 150.0 * 2.0);
    let (blue, wide) = (shown(0), shown(1));
    assert!(shows_at(&blue, inside, BLUE) && !shows_at(&blue, beside, BLUE));
    assert!(shows_at(&wide, inside, RED) && shows_at(&wide, beside, RED));
    assert_eq!(options[1]["only_in_states"], 1);
    let changes = asked.json["page"]["options"][0]["changes"].as_array();
    let is_the_colour = |change: &Value| {
        change["selector"] == "#card"
            && change["property"] == "background-color"
            && (&change["was"], &change["then"])
                == (&json!("rgb(220, 30, 30)"), &json!("rgb(20, 90, 200)"))
    };
    assert!(changes.unwrap().iter().any(is_the_colour), "{changes:?}");
    offering.assert_is_as_written();

    offering.try_on(1, &[]).unwrap();
    offering
        .window
        .live_picture("the blue way on the live page", |_, picture| {
            shows_at(picture, (100.0, 150.0), BLUE)
        });
    let shot = offering.session.ask(&["screenshot"]);
    assert_eq!(shot["result"]["trial"]["option"], 1);
    offering.try_on(2, &[70.0]).unwrap();
    assert_eq!(offering.style("width"), "270px");
    assert_eq!(offering.style("background-color"), "rgb(220, 30, 30)");
    assert_eq!(offering.session.evaluate("document.styleSheets.length"), 1);
    assert!(offering.try_on(2, &[101.0]).is_err());
    assert!(offering.try_on(3, &[]).is_err());
    assert_eq!(offering.style("width"), "270px");

    let asked = offering.annotation();
    let chosen = offering.choose(asked.seen(), Some(2), &[70.0]);
    chosen.unwrap();
    offering.assert_is_as_written();
    let twice = offering.choose(asked.seen(), Some(2), &[70.0]);
    assert!(
        twice.is_ok(),
        "the same choice again is no other: {twice:?}"
    );
    let another = offering.choose(asked.seen(), Some(1), &[]);
    assert_eq!(another.unwrap_err().code, ErrorCode::Conflict);
    assert_eq!(offering.annotation().review.talk.len(), 2);

    let session = &offering.session;
    let handed = session.ask(&["feedback", "wait", "--timeout-secs", "60"]);
    let choice = &handed["result"]["annotations"][0]["choice"];
    assert_eq!(choice["option"], 2);
    let css = choice["css"].as_str().unwrap();
    assert!(css.contains("--more: 70px"), "{css}");
    assert!(handed["page"]["prompt"].as_str().unwrap().contains(css));
    let chosen = picture_in(path_in(&choice["picture"], "path"));
    assert!(shows_at(&chosen, (300.0 * 2.0, 150.0 * 2.0), RED));

    let name = offering.name.clone();
    session.ask(&["feedback", "start", &name]);
    let compared = |width: &str| {
        Offering::write(
            &offering.page,
            &format!("background: rgb(220, 30, 30); width: {width}"),
        );
        session.ask(&["reload"]);
        let done = session.ask(&["feedback", "done", &name, "広くした"]);
        let comparison = done["result"]["annotation"]["after"]["comparison"].clone();
        (comparison, done["page"]["differing"].clone())
    };
    let (comparison, differing) = compared("240px");
    assert!(comparison["differing"].as_u64().unwrap() > 0);
    let listed = differing[0]["differing"].as_array().unwrap();
    let is_the_width = |told: &Value| {
        told["property"] == "width" && told["then"] == "270px" && told["now"] == "240px"
    };
    assert!(listed.iter().any(is_the_width), "{listed:?}");
    let id = name.parse().unwrap();
    let text = "案と幅が違う".to_owned();
    let answered = offering.window.ask(Request::FeedbackReply { id, text });
    answered.unwrap();
    session.ask(&["feedback", "start", &name]);
    let (comparison, differing) = compared("calc(200px + 70px)");
    assert_eq!(comparison["differing"], 0, "{differing}");
    assert!(comparison["same"].as_u64().unwrap() > 0);
}

fn measures_ways(_: &World) {
    let offering = Offering::begun();
    let items = "<p class=item>x</p>".repeat(8);
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'>\
         <style>#card {{ width: 200px; height: 100px; color: rgb(0, 0, 0); \
         transition: all 9s; margin: 100px 0 0 40px }} #card::before {{ content: 'a' }} \
         #firm {{ width: 50px !important }}</style>\
         <div id=card><i>i</i></div><div id=firm></div>{items}"
    );
    fs::write(&offering.page, body).unwrap();
    offering.session.ask(&["reload"]);
    let refused = offering.offer(r##"[{"name": "a", "css": "#firm { width: 90px }"}]"##);
    let message = refused.json["error"]["message"].as_str().unwrap();
    assert!(message.contains("何も変わりません"), "{message}");

    let moving = "#card { width: 300px; i { color: rgb(1, 2, 3) } } \
                  #card::before { content: 'b, c' } \
                  @media (min-width: 9000px) { #card { height: 1px } } \
                  @media (max-width: 9000px) { #card { height: 50px } }";
    let many = ".item, .none { padding-left: 7px }";
    let ways = json!([{"name": "動く", "css": moving}, {"name": "多い", "css": many}]);
    let asked = offering.offer(&ways.to_string());
    assert_eq!(asked.code, 0, "{}", asked.json);
    let told = |change: &Value| {
        ["selector", "property", "was", "then"].map(|of| change[of].as_str().unwrap().to_owned())
    };
    let changes = asked.json["page"]["options"][0]["changes"].as_array();
    let mut changes: Vec<[String; 4]> = changes.unwrap().iter().map(told).collect();
    changes.sort();
    let expected = [
        ["#card", "content", "\"a\"", "\"b, c\""],
        ["#card", "height", "100px", "50px"],
        ["#card", "width", "200px", "300px"],
        [
            "#card > i:nth-of-type(1)",
            "color",
            "rgb(0, 0, 0)",
            "rgb(1, 2, 3)",
        ],
    ];
    assert_eq!(changes, expected.map(|change| change.map(str::to_owned)));
    let many = &asked.json["result"]["options"][1];
    assert_eq!(
        (&many["changes"], &many["left_out"]),
        (&json!(5), &json!(3))
    );
}

fn ends_a_trial(_: &World) {
    let mut offering = Offering::begun();
    let ask = |offering: &Offering| {
        let asked = offering.offer(TWO_WAYS);
        assert_eq!(asked.code, 0, "{}", asked.json);
    };
    ask(&offering);
    offering.try_on(1, &[]).unwrap();
    offering.session.ask(&["reload"]);
    offering.assert_is_as_written();
    offering.try_on(1, &[]).unwrap();
    offering.window.freeze();
    assert_eq!(offering.session.status()["result"]["trial"], Value::Null);
    let frozen = offering.try_on(1, &[]);
    assert!(frozen.is_err(), "{frozen:?}");
    offering.window.ask(Request::Unfreeze).unwrap();
    offering.assert_is_as_written();

    offering.try_on(1, &[]).unwrap();
    let id = offering.name.parse().unwrap();
    let text = "どちらでもなく緑に".to_owned();
    let answered = offering.window.ask(Request::FeedbackReply { id, text });
    answered.unwrap();
    offering
        .session
        .status_when("no trial after an answer", |status| {
            status["result"]["trial"].is_null()
        });
    offering.assert_is_as_written();

    offering.session.ask(&["feedback", "start", &offering.name]);
    ask(&offering);
    let old = offering.annotation().seen();
    offering.choose(old, None, &[]).unwrap();
    let kept = offering.session.ask(&["feedback", "list"]);
    let kept = &kept["result"]["annotations"][0];
    assert_eq!(
        (&kept["state"], &kept["choice"]["option"]),
        (&json!("handed"), &Value::Null)
    );
    offering.assert_is_as_written();

    offering.session.ask(&["feedback", "start", &offering.name]);
    ask(&offering);
    offering.try_on(1, &[]).unwrap();
    let elsewhere = offering.session.repo.join("other.html");
    fs::write(&elsewhere, document("Other", "<div id=card></div>")).unwrap();
    offering.session.open(&file_url(&elsewhere));
    let moved = offering.try_on(1, &[]);
    assert_eq!(moved.unwrap_err().code, ErrorCode::Conflict);
    offering.session.open(&file_url(&offering.page));
    offering.try_on(1, &[]).unwrap();
    assert_eq!(offering.style("background-color"), "rgb(20, 90, 200)");
    let Offering {
        session,
        window,
        page,
        name,
    } = offering;
    drop(window);
    session.status_when("no trial without a window", |status| {
        status["result"]["trial"].is_null()
    });
    let window = Window::open(&session);
    let offering = Offering {
        session,
        window,
        page,
        name,
    };
    offering.assert_is_as_written();
}

struct Person<'a> {
    window: Window,
    session: &'a Session,
}

impl<'a> Person<'a> {
    fn at(session: &'a Session) -> Self {
        let mut window = Window::open(session);
        window.live_picture("a live picture", |_, _| true);
        Person { window, session }
    }

    fn middle_of(&self, selector: &str) -> (f64, f64) {
        let expression = format!(
            "(() => {{ const e = document.querySelector({selector:?}); e.scrollIntoViewIfNeeded(); \
             const b = e.getBoundingClientRect(); return [b.x + b.width / 2, b.y + b.height / 2] }})()"
        );
        let middle = self.session.evaluate(&expression);
        (middle[0].as_f64().unwrap(), middle[1].as_f64().unwrap())
    }

    fn live(&mut self) -> u64 {
        match self.window.ask(Request::Status) {
            Ok(Reply::Session(view)) => view.live,
            other => panic!("{other:?}"),
        }
    }

    fn input(&mut self, event: InputEvent) {
        let live = self.live();
        self.window.ask(Request::Input { live, event }).unwrap();
    }

    fn click_at(&mut self, place: (f64, f64)) {
        let live = self.live();
        for answer in self.window.press(live, place) {
            answer.unwrap();
        }
    }

    fn click(&mut self, selector: &str) {
        self.click_at(self.middle_of(selector));
    }

    fn write(&mut self, text: &str) {
        for letter in text.chars() {
            self.input(InputEvent::Insert {
                text: letter.into(),
            });
        }
    }

    fn key(&mut self, name: &str) {
        self.input(web_preview::keys::parse(name).unwrap().into());
    }
}

fn steps_of(session: &Session) -> Vec<Value> {
    let listed = session.ask(&["steps", "list", "--limit", "200"]);
    let steps = listed["result"]["steps"].as_array().unwrap();
    let pages = listed["page"]["steps"].as_array().unwrap();
    let whole = steps.iter().zip(pages).map(|(step, page)| {
        let mut step = step.clone();
        step["page"] = page.clone();
        step
    });
    whole.collect()
}

fn kinds_of(steps: &[Value]) -> Vec<&str> {
    steps
        .iter()
        .map(|step| step["kind"].as_str().unwrap())
        .collect()
}

fn a_form_that(does: &str) -> String {
    document(
        "Order",
        &format!(
            "<form onsubmit='event.preventDefault()'>\
             <label for=name>Your name</label><input id=name>\
             <label>Size <select id=size style='width: 200px; height: 30px'>\
             <option>small</option><option disabled>none</option><option>large</option></select></label>\
             <label id=terms><input type=checkbox id=agree> I agree</label>\
             <button id=save type=button><b>Save</b></button></form><p id=done></p>\
             <script>save.onclick = () => {{ {does}\
             done.textContent = [document.getElementById('name').value, size.value, agree.checked].join() }}</script>"
        ),
    )
}

fn repeats_the_steps(world: &World) {
    let session = &Session::in_a_worktree();
    let page = session.repo.join("order.html");
    let broken = world.site.url("/broken");
    let fails = format!("console.error('not saved'); fetch('{broken}').catch(() => {{}});");
    fs::write(&page, a_form_that(&fails)).unwrap();
    session.open(&file_url(&page));
    let mut person = Person::at(session);
    person.click("#name");
    person.write("山田");
    person.click("#size");
    person.key("End");
    person.key("Enter");
    person.click("#terms");
    person.click("#save");
    let wanted = json!("山田,large,true");
    let shown = "done.textContent";
    until(LONG, "the order", || {
        (session.evaluate(shown) == wanted).then_some(())
    });
    until(LONG, "the failure of the step", || {
        let steps = steps_of(session);
        let last = steps.last()?;
        (last["errors"].as_u64() >= Some(1) && last["failed_requests"] == 1).then_some(())
    });
    let steps = steps_of(session);
    assert_eq!(
        kinds_of(&steps),
        ["open", "click", "enter", "choose", "click", "click"],
        "{steps:#?}"
    );
    assert_eq!(steps[0]["by"], "agent");
    assert!(steps[1..].iter().all(|step| step["by"] == "person"));
    assert_eq!(steps[2]["page"]["element"]["name"], "Your name");
    assert_eq!(steps[3]["page"]["option"], "large");
    assert_eq!(steps[5]["page"]["element"]["selector"], "#save");
    assert_eq!(steps[5]["page"]["element"]["name"], "Save");
    assert!(!json!(steps).to_string().contains("山田"));

    let frame = person.window.freeze();
    let trail = frame.trail.as_ref().expect("the steps of the picture");
    assert_eq!((trail.span.from, trail.span.to), (1, 6));
    let mark = MarkRequest::Region(CssRect {
        x: 10.0,
        y: 10.0,
        width: 50.0,
        height: 50.0,
    });
    person.window.mark(frame.id, mark);
    let refused = session.run(&["steps", "replay"]);
    assert_eq!(error_code(&refused), "conflict");
    let handed = session.ask(&["feedback", "list", "--prompt"]);
    let prompt = handed["page"]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("steps replay --tab 1 --from 1 --to 6"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Your name") && !prompt.contains("山田"),
        "{prompt}"
    );
    person.window.ask(Request::Unfreeze).unwrap();

    let same = session.ask(&["steps", "replay", "--from", "1", "--to", "6"]);
    let result = &same["result"];
    assert_eq!(result["state"], "done");
    assert_eq!(result["before"], result["now"], "{result:#}");
    assert_eq!(session.evaluate(shown), wanted);

    fs::write(&page, a_form_that("")).unwrap();
    let fixed = session.ask(&["steps", "replay", "--from", "1", "--to", "6"]);
    let result = &fixed["result"];
    assert!(result["before"]["errors"].as_u64() >= Some(1));
    assert_eq!(result["now"], json!({"errors": 0, "failed_requests": 0}));
    assert_eq!(session.evaluate(shown), wanted);
    assert_eq!(steps_of(session).len(), 6, "a replay adds no steps");
}

fn repeats_every_kind(_: &World) {
    let session = &Session::in_a_worktree();
    let page = session.repo.join("kinds.html");
    let body = "<style>body { margin: 0 } #card { width: 300px; height: 80px; background: silver }\
         #inner { margin: 20px 100px; width: 100px; height: 40px }</style>\
         <button id=twice>twice</button><input id=seek aria-label=Seek>\
         <textarea id=note aria-label=Note></textarea><div id=rich contenteditable>rich</div>\
         <div id=card><button id=inner>inner</button></div>\
         <canvas id=board width=100 height=60></canvas><input type=file id=file>\
         <p id=heard></p><a id=next href='#next'>next</a>\
         <script>const all = []; const say = (what) => { all.push(what); heard.textContent = all.join(' ') };\
         twice.ondblclick = () => say('double'); inner.onclick = (e) => { e.stopPropagation(); say('inner') };\
         card.onclick = () => say('card');\
         board.onclick = (e) => say('board' + (e.offsetX < 50 ? 'left' : 'right'));\
         addEventListener('keydown', (e) => { if (e.ctrlKey && e.key === 'k') { e.preventDefault(); say('palette') } });\
         seek.onkeydown = (e) => { if (e.key === 'Enter') say('found:' + seek.value) };\
         file.onchange = () => say('files' + file.files.length);\
         onhashchange = () => say('hash');</script>";
    fs::write(&page, document("Kinds", body)).unwrap();
    session.open(&file_url(&page));
    let mut person = Person::at(session);
    let place = person.middle_of("#twice");
    let live = person.window.view().live;
    for count in [1, 2] {
        for answer in person.window.press_counted(live, place, count) {
            answer.unwrap();
        }
    }
    person.click("#seek");
    person.write("noa");
    person.key("Enter");
    person.key("Control+k");
    person.click("#note");
    person.write("one");
    person.key("Enter");
    person.write("two");
    person.click("#rich");
    person.key("Control+a");
    person.write("new");
    let (x, y) = person.middle_of("#card");
    person.click_at((x - 140.0, y));
    let (x, y) = person.middle_of("#board");
    person.click_at((x + 30.0, y));
    let picture = session.repo.join("picture.png");
    fs::write(&picture, encode_png(&plain_picture()).unwrap()).unwrap();
    session.ask(&["upload", picture.to_str().unwrap(), "--selector", "#file"]);
    session.ask(&["click", "--selector", "#next"]);
    person.key("Tab");
    person.key("ArrowDown");
    person.key("ArrowDown");
    let read = "[heard.textContent, note.value, rich.innerText.trim(), seek.value]";
    let wanted = json!([
        "double found:noa palette card boardright files1 hash",
        "one\ntwo",
        "new",
        "noa"
    ]);
    until(LONG, "everything that is done", || {
        (session.evaluate(read) == wanted).then_some(())
    });
    let steps = steps_of(session);
    let kinds = [
        "open", "click", "click", "enter", "press", "press", "click", "enter", "click", "enter",
        "click", "click", "upload", "click", "press", "press",
    ];
    assert_eq!(kinds_of(&steps), kinds, "{steps:#?}");
    assert_eq!(steps[1]["count"], 2);
    assert_eq!(steps[5]["key"], "Control+k");
    assert_eq!(
        (&steps[12]["by"], &steps[12]["files"]),
        (&json!("agent"), &json!(1))
    );
    let last = steps.last().unwrap();
    assert_eq!((&last["times"], &last["by"]), (&json!(2), &json!("person")));
    assert!(steps.iter().all(|step| step["cannot_repeat"].is_null()));

    let said = session.ask(&["steps", "replay"]);
    assert_eq!(said["result"]["state"], "done", "{said:#}");
    assert_eq!(session.evaluate(read), wanted);
}

fn plain_picture() -> Rgba {
    Rgba {
        width: 2,
        height: 2,
        pixels: vec![255; 16],
    }
}

fn stops_at_a_password(_: &World) {
    const PASSWORD: &str = "e2e-entered-5b0c77";
    let session = &Session::in_a_worktree();
    let page = session.repo.join("login.html");
    let body = "<label>Mail<input id=mail></label><label>Password<input id=pass type=password></label>\
         <button id=show onclick=\"pass.type = 'text'\">show</button>\
         <button id=enter onclick=\"done.textContent = pass.value.length + ' ' + mail.value\">enter</button><p id=done></p>";
    fs::write(&page, document("Log in", body)).unwrap();
    session.open(&file_url(&page));
    let mut person = Person::at(session);
    person.click("#mail");
    person.write("a@b");
    person.click("#show");
    person.click("#pass");
    person.write(PASSWORD);
    session.ask(&["reload"]);
    person.window.live_picture("the page again", |_, _| true);
    person.click("#mail");
    person.write("a@b");
    person.click("#pass");
    person.write("e2e-");
    person.click("#show");
    person.click("#pass");
    person.write(PASSWORD);
    person.click("#enter");
    let steps = steps_of(session);
    let hidden: Vec<&Value> = steps
        .iter()
        .filter(|step| step["cannot_repeat"] == "secret")
        .collect();
    assert_eq!(hidden.len(), 3, "{steps:#?}");
    let hidden = &hidden[1..];

    let stopped = session.run(&["steps", "replay"]);
    assert_eq!((stopped.code, error_code(&stopped)), (6, "condition_unmet"));
    let result = &stopped.json["result"];
    assert_eq!(result["stopped_at"], hidden[0]["seq"]);
    assert_eq!(session.evaluate("mail.value"), "a@b");
    let go_on = result["go_on_from"].to_string();
    let stopped = session.run(&["steps", "replay", "--from", &go_on]);
    assert_eq!(stopped.json["result"]["stopped_at"], hidden[1]["seq"]);
    let go_on = stopped.json["result"]["go_on_from"].to_string();
    person.write(PASSWORD);
    session.ask(&["steps", "replay", "--from", &go_on]);
    let done = format!("{} a@b", PASSWORD.len());
    assert_eq!(session.evaluate("done.textContent"), done);
    session.ask(&["steps", "list"]);
    assert!(!lock(&SAID).contains(PASSWORD));
}

fn names_what_it_cannot_repeat(world: &World) {
    let session = &Session::in_a_worktree();
    let page = session.repo.join("hard.html");
    let write = |of_button: &str| {
        let body = format!(
            "<style>iframe {{ width: 200px; height: 60px }} #drag {{ width: 100px; height: 40px;\
             background: silver; user-select: none }}</style>\
             <button id={of_button}>first</button><input type=range id=range>\
             <div id=host></div><div id=drag></div>\
             <iframe srcdoc='<body style=\"margin:0\"><button style=\"width:200px;height:60px\">framed</button>'></iframe>\
             <script>host.attachShadow({{mode: 'open'}}).innerHTML = '<button style=\"width: 200px\">inside</button>'</script>"
        );
        fs::write(&page, document("Hard", &body)).unwrap();
    };
    write("first");
    session.open(&file_url(&page));
    let mut person = Person::at(session);
    person.click("#first");
    let (x, y) = person.middle_of("#range");
    person.click_at((x + 30.0, y));
    person.click("#host");
    person.click("iframe");
    let (x, y) = person.middle_of("#drag");
    let live = person.window.view().live;
    let mods = Mods::default();
    let button = Button::Left;
    for event in [
        InputEvent::Press {
            x,
            y,
            button,
            count: 1,
            held: vec![],
            mods,
        },
        InputEvent::Move {
            x: x + 30.0,
            y,
            held: vec![button],
            mods,
        },
        InputEvent::Release {
            x: x + 30.0,
            y,
            button,
            count: 1,
            held: vec![],
            mods,
        },
    ] {
        person.window.ask(Request::Input { live, event }).unwrap();
    }
    session.ask(&["click", "--at", "2,2"]);
    let steps = steps_of(session);
    let obstacles: Vec<&Value> = steps.iter().map(|step| &step["cannot_repeat"]).collect();
    let wanted = json!([null, null, "value", "shadow_root", "frame", "gesture", null]);
    assert_eq!(json!(obstacles), wanted, "{steps:#?}");

    let stopped = session.run(&["steps", "replay"]);
    assert_eq!(stopped.json["result"]["stopped_at"], 3);
    write("renamed");
    let begun = Instant::now();
    let stopped = session.run(&["steps", "replay"]);
    assert_eq!(stopped.code, 6);
    assert_eq!(stopped.json["result"]["stopped_at"], 2);
    assert_eq!(stopped.json["result"]["reason"]["code"], "not_found");
    assert!(
        begun.elapsed() >= Duration::from_secs(5),
        "it waits for what may appear"
    );
    let missing = session.run(&["steps", "replay", "--from", "99"]);
    assert_eq!((missing.code, error_code(&missing)), (1, "not_found"));

    session.open(&world.site.url("/blank"));
    let none = session.run(&["steps", "replay", "--from", "8"]);
    assert_eq!(none.code, 0, "a page that is only opened");
}

fn takes_over_a_replay(_: &World) {
    let session = &Session::in_a_worktree();
    let page = session.repo.join("slow.html");
    let body = "<button id=go onclick='setTimeout(() => { late.hidden = false }, 1500)'>go</button>\
         <button id=late hidden onclick='count.textContent += 1'>late</button><p id=count></p>";
    fs::write(&page, document("Slow", body)).unwrap();
    session.open(&file_url(&page));
    let mut person = Person::at(session);
    person.click("#go");
    until(LONG, "the late button", || {
        (session.evaluate("late.hidden") == false).then_some(())
    });
    session.ask(&["click", "--selector", "#late"]);
    let steps = steps_of(session);
    assert_eq!(steps[1]["by"], "person");
    assert_eq!(steps[2]["by"], "agent");
    session.ask(&["steps", "replay"]);
    assert_eq!(
        session.evaluate("count.textContent"),
        "1",
        "it waited for the button"
    );

    thread::scope(|scope| {
        let replay = scope.spawn(|| session.run(&["steps", "replay"]));
        person.window.until("a replay", |window| {
            let running = window.view().steps?.replaying?;
            (running.done == 2).then_some(())
        });
        let refused = session.run(&["click", "--selector", "#go"]);
        assert_eq!(error_code(&refused), "conflict");
        person.click_at((300.0, 300.0));
        let stopped = replay.join().unwrap();
        assert_eq!(stopped.code, 6);
        assert_eq!(stopped.json["result"]["reason"]["code"], "conflict");
    });
    assert_eq!(session.evaluate("count.textContent"), "");
    let from_the_start = ["steps", "replay", "--from", "1", "--to", "3"];
    let late = session.run(&[&from_the_start[..], &["--timeout-secs", "1"]].concat());
    assert_eq!(
        (late.code, &late.json["result"]["state"]),
        (6, &json!("stopped"))
    );
    session.ask(&["click", "--selector", "#go"]);
}

fn refuses_files(world: &World) {
    let session = Session::in_a_worktree();
    let local = format!("file://{LOCAL_FILE}");
    let refused = session.run(&["open", &local]);
    assert_eq!(
        (refused.code, error_code(&refused)),
        (1, "navigation_refused")
    );

    let page = session.repo.join("page.html");
    let body = format!("<a id=leave href='{local}'>leave</a><iframe src='{local}'></iframe>");
    fs::write(&page, document("From the worktree", &body)).unwrap();
    let url = file_url(&page);
    let is_stopped = |entry: &Value| entry["url"] == *local && !entry["failure"].is_null();
    session.open(&url);
    session.status_when("the title of the file", |status| {
        status["page"]["title"] == "From the worktree"
    });
    session.message(&format!("ファイルの読み込みを止めました: {local}"));
    session.entry_when("network", "the stopped frame", is_stopped);
    session.ask(&["click", "--selector", "#leave"]);
    let left = session.status_when("the refusal of the link", |status| {
        status["result"]["load"]["state"] == "failed"
    });
    let reason = left["page"]["load_reason"].as_str().unwrap();
    assert!(reason.contains("ワークツリー"), "{reason}");
    let shown = session.evaluate("document.documentElement.innerText");
    assert_no_content_of_the_local_file(shown.as_str().unwrap());

    session.open(&world.site.url("/files"));
    session.ask(&["click", "--selector", "#leave"]);
    let shown = session.evaluate("location.pathname + document.documentElement.innerText");
    assert_no_content_of_the_local_file(shown.as_str().unwrap());
    assert!(shown.as_str().unwrap().starts_with("/files"), "{shown}");
    let in_the_frame = session.run(&["inspect", "--at", "50,60"]);
    assert_eq!(in_the_frame.code, 0, "{in_the_frame:?}");
    assert_no_content_of_the_local_file(&lock(&SAID));
}

fn needs_a_worktree(_: &World) {
    let bare = Session::without_a_worktree();
    let with_an_empty_entry = Session::without_a_worktree();
    fs::create_dir(with_an_empty_entry.repo.join(".git")).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let root = Session::of_the_root();
    for (session, directory) in [
        (&bare, bare.repo.as_path()),
        (&with_an_empty_entry, &with_an_empty_entry.repo),
        (&root, elsewhere.path()),
    ] {
        let page = directory.join("page.html");
        fs::write(&page, document("A file", "")).unwrap();
        let refused = session.run(&["open", &file_url(&page)]);
        assert_eq!(
            (refused.code, error_code(&refused)),
            (1, "navigation_refused"),
            "{}",
            session.repo.display()
        );
        assert_eq!(session.status()["page"]["url"], "");
    }
}

fn page_made_content(world: &World) {
    let bare = Session::without_a_worktree();
    for session in [&world.shared, &bare] {
        session.open(&world.site.url("/inline.html"));
        let kinds = [
            "data image",
            "blob image",
            "data style sheet",
            "blob worker",
            "data frame",
            "blob frame",
            "srcdoc frame",
            "sandboxed frame",
        ];
        for kind in kinds {
            until(LONG, kind, || {
                (session.evaluate("window.works")[kind] == true).then_some(())
            });
        }
        session.ask(&["click", "--selector", "#leave"]);
        let left = session.status_when("the reason", |status| {
            status["result"]["load"]["state"] == "failed"
        });
        let reason = left["page"]["load_reason"].as_str().unwrap();
        assert!(reason.contains("（blob:）"), "{reason}");
        until(LONG, "about:blank", || {
            (session.evaluate("location.href") == "about:blank").then_some(())
        });
        assert_eq!(session.status()["page"]["load_reason"], *reason);
    }
}

fn nested_sites(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/outer"));
    let entry = session.message("from the innermost frame");
    let url = format!("http://nested.localhost:{}/innermost", world.site.port);
    assert_eq!(entry["url"], *url);
}

fn tabs_in(status: &Value) -> Vec<(u64, bool)> {
    let tabs = status["result"]["tabs"].as_array().unwrap().iter();
    tabs.map(|tab| (tab["id"].as_u64().unwrap(), tab["active"] == true))
        .collect()
}

fn active_in(status: &Value) -> u64 {
    status["result"]["tab"].as_u64().unwrap()
}

fn opened_by_a_click(session: &Session, selector: &str) -> (String, String) {
    let opener = active_in(&session.status());
    session.ask(&["click", "--selector", selector]);
    let status = session.status_when("the tab of the popup", |status| {
        active_in(status) != opener && status["result"]["load"]["state"] == "loaded"
    });
    (opener.to_string(), active_in(&status).to_string())
}

fn popup(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/opener"));
    let mut window = Window::open(session);
    window.live_picture("the page", |_, _| true);
    let (opener, opened) = opened_by_a_click(session, "#open");
    let status = session.status();
    assert_eq!(status["page"]["url"], world.site.url("/popup"));
    assert_eq!(status["result"]["viewport"]["width"], 390);
    let tabs = status["result"]["tabs"].as_array().unwrap();
    assert_eq!(tabs[1]["opener"].to_string(), opener);

    let blue = "document.body.style.background = 'rgb(20, 90, 200)'";
    session.ask(&["evaluate", blue, "--tab", &opener]);
    session.ask(&["type", "続き", "--selector", "#field", "--tab", &opener]);
    let typed = session.ask(&[
        "evaluate",
        "location.pathname + field.value",
        "--tab",
        &opener,
    ]);
    assert_eq!(typed["page"]["value"], "/opener続き");
    let shot = session.ask(&["screenshot", "--tab", &opener]);
    let picture = picture_in(path_in(&shot["result"], "path"));
    assert_eq!((picture.width, picture.height), (780, 1688));
    assert!(shows_at(&picture, (400.0, 800.0), BLUE));
    assert_eq!(active_in(&session.status()).to_string(), opened);

    let is_the_opener = |_: &FrameMeta, picture: &Rgba| {
        (picture.width, picture.height) == (390, 844) && shows_at(picture, (200.0, 400.0), BLUE)
    };
    session.ask(&["tab", "select", &opener]);
    window.live_picture("the opener beside its popup", is_the_opener);
    session.ask(&["tab", "select", &opened]);
    window.live_picture("the popup", |_, picture| {
        (picture.width, picture.height) == (390, 844) && shows_at(picture, (200.0, 400.0), WHITE)
    });
    session.ask(&["tab", "close", &opened]);
    window.live_picture("the opener after its popup", is_the_opener);
}

fn works_across_tabs(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/shop"));
    let (shop, pay) = opened_by_a_click(session, "#pay");
    assert_eq!(session.evaluate("cart.textContent"), "tea login=mika");
    session.ask(&["click", "--selector", "#tell"]);
    until(LONG, "the message in the other tab", || {
        let said = session.ask(&["evaluate", "state.textContent", "--tab", &shop]);
        (said["page"]["value"] == "asked").then_some(())
    });
    session.ask(&["evaluate", "console.log('from the shop')", "--tab", &shop]);
    let texts = |tab: &str| {
        let listed = session.ask(&["console", "--tab", tab])["page"]["console"].to_string();
        listed.contains("from the shop")
    };
    assert_eq!((texts(&shop), texts(&pay)), (true, false));
    let seen = "document.visibilityState + ' ' + document.hasFocus()";
    for tab in [&shop, &pay] {
        let said = session.ask(&["evaluate", seen, "--tab", tab]);
        assert_eq!(said["page"]["value"], "visible true");
    }
}

fn records_beside_a_popup(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/opener"));
    session.ask(&["record", "start"]);
    let (opener, _) = opened_by_a_click(session, "#open");
    let blue = "document.body.style.background = 'rgb(20, 90, 200)'";
    session.ask(&["evaluate", blue, "--tab", &opener]);
    thread::sleep(Duration::from_secs(1));
    let stopped = session.ask(&["record", "stop", "--tab", &opener]);
    assert_eq!(stopped["result"]["ended"], "stopped");
    assert_eq!(stopped["result"]["width"], 390);
    let movie = Movie::open(path_in(&stopped["result"], "mov_path")).unwrap();
    let (_, last) = movie.frame(movie.frames() - 1).unwrap();
    let last = decode(ImageFormat::Jpeg, &last).unwrap();
    assert_eq!((last.width, last.height), (390, 844));
    assert!(is_like(colour_at(&last, 200.0, 400.0), BLUE));
}

fn acts_beside_a_frozen_opener(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/shop"));
    let mut window = Window::open(session);
    let (shop, pay) = opened_by_a_click(session, "#pay");
    let tab = shop.parse().unwrap();
    window.ask(Request::TabSelect { tab }).unwrap();
    window.live_picture("the opener", |_, _| true);
    window.freeze();
    let beside = session.run(&["evaluate", "cart.textContent", "--tab", &pay]);
    let shot = session.run(&["screenshot", "--tab", &pay]);
    assert_eq!(beside.json["page"]["value"], "tea login=mika");
    assert_eq!(shot.code, 0, "{}", shot.json);
    let heard = "tell.onclick = () => { cart.textContent = 'clicked' }";
    session.ask(&["evaluate", heard, "--tab", &pay]);
    let click = ["click", "--selector", "#tell", "--tab", &pay];
    assert_eq!(error_code(&session.run(&click)), "conflict");
    window.ask(Request::Unfreeze).unwrap();
    session.ask(&click);
    until(LONG, "the click after the freeze", || {
        let said = session.ask(&["evaluate", "cart.textContent", "--tab", &pay]);
        (said["page"]["value"] == "clicked").then_some(())
    });
}

fn acts_beside_a_frozen_page_it_cannot_reach(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/links"));
    let mut window = Window::open(session);
    let (links, popup) = opened_by_a_click(session, "#link");
    let tab = links.parse().unwrap();
    window.ask(Request::TabSelect { tab }).unwrap();
    window.live_picture("the opener", |_, _| true);
    window.freeze();
    let heard = "onclick = () => { document.title = 'clicked' }";
    session.ask(&["evaluate", heard, "--tab", &popup]);
    session.ask(&["click", "--selector", "body", "--tab", &popup]);
    until(LONG, "the click beside the frozen page", || {
        let said = session.ask(&["evaluate", "document.title", "--tab", &popup]);
        (said["page"]["value"] == "clicked").then_some(())
    });
}

fn shows_a_written_popup(world: &World) {
    for page in ["/writes", "/writes-marked"] {
        shows_the_popup_that_is_written_by(world, page);
    }
}

fn shows_the_popup_that_is_written_by(world: &World, page: &str) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url(page));
    let mut window = Window::open(session);
    let (opener, _) = opened_by_a_click(session, "#open");
    window.until("the written popup", |window| {
        let view = window.view();
        (view.url == "about:blank" && view.title == "Written").then_some(())
    });
    window.live_picture("the written page", |_, picture| {
        shows_at(picture, (20.0, 400.0), BLUE)
    });
    let live = window.view().live;
    for answer in window.press(live, (200.0, 300.0)) {
        answer.unwrap();
    }
    until(LONG, "the click", || {
        let said = session.ask(&["evaluate", "window.heard", "--tab", &opener]);
        (said["page"]["value"] == "ok").then_some(())
    });
}

fn tabs_after_an_end(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/one"));
    for _ in 0..3 {
        session.ask(&["tab", "new", &world.site.url("/second"), "--background"]);
    }
    let browser = session.running().browser;
    // SAFETY: kill accesses no memory of this process; the browser is one this test started.
    assert_eq!(unsafe { libc::kill(browser, libc::SIGTERM) }, 0);
    let status = session.status_when("crashed tabs", |status| {
        let tabs = status["result"]["tabs"].as_array().unwrap();
        tabs.iter().all(|tab| tab["crashed"] == true)
    });
    assert_eq!(tabs_in(&status).len(), 4);
}

fn closes_itself(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/shop"));
    let mut window = Window::open(session);
    let (shop, _) = opened_by_a_click(session, "#pay");
    // The click closes the tab it is made in, which may be gone before it answers.
    let clicked = session.run(&["click", "--selector", "#done"]);
    if clicked.code != 0 {
        assert_eq!(error_code(&clicked), "outcome_unknown", "{}", clicked.json);
    }
    // The tab may still answer for itself while it closes.
    let status = session.status_when("the opener as the one tab", |status| {
        tabs_in(status).len() == 1 && active_in(status).to_string() == shop
    });
    assert_eq!(status["result"]["phase"]["state"], "ready");
    until(LONG, "the message", || {
        (session.evaluate("state.textContent") == "paid").then_some(())
    });
    window.until("the view of the opener", |window| {
        (window.view().title == "Shop").then_some(())
    });
}

fn manages_tabs(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/one"));
    let first = active_in(&session.status());
    let second_page = world.site.url("/second");
    let opened = session.ask(&[
        "tab",
        "new",
        &second_page,
        "--viewport",
        "desktop",
        "--background",
    ]);
    assert_eq!(opened["page"]["url"], *second_page);
    let second = active_in(&opened);
    assert_eq!(opened["result"]["viewport"]["width"], 1280);
    let status = session.status();
    assert_eq!(tabs_in(&status), [(first, true), (second, false)]);
    assert_eq!(status["result"]["viewport"]["width"], 390);

    let chosen = session.ask(&["tab", "select", &second.to_string()]);
    assert_eq!(chosen["page"]["title"], "/second");
    assert_eq!(session.evaluate("innerWidth"), 1280);
    session.ask(&["tab", "close", &second.to_string()]);
    assert_eq!(tabs_in(&session.ask(&["tab", "list"])), [(first, true)]);
    let gone = session.run(&["status", "--tab", &second.to_string()]);
    assert_eq!(error_code(&gone), "not_found");
    let last = session.run(&["tab", "close", &first.to_string()]);
    assert_eq!(error_code(&last), "conflict");
    let blank = session.ask(&["tab", "new"]);
    assert_eq!(blank["page"]["url"], "");
    session.open(&second_page);
    assert_eq!(session.evaluate("location.pathname"), "/second");
}

fn follows_the_tab(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/one"));
    session.evaluate("document.body.style.background = 'rgb(20, 90, 200)'");
    let mut window = Window::open(session);
    window.live_picture("the first tab", |_, picture| {
        shows_at(picture, (200.0, 400.0), BLUE)
    });
    let first = window.view().tab;
    let left_behind = window.view().live;
    let opened = window.ask(Request::TabNew {
        url: Some(world.site.url("/second")),
        viewport: None,
        background: false,
    });
    assert!(matches!(opened, Ok(Reply::Session(_))), "{opened:?}");
    window.until("the second tab", |window| {
        (window.view().title == "/second").then_some(())
    });
    window.live_picture("the second tab", |_, picture| {
        shows_at(picture, (200.0, 400.0), WHITE)
    });
    let [late, _] = window.press(left_behind, (10.0, 10.0));
    assert!(late.is_err());

    window.ask(Request::TabSelect { tab: first }).unwrap();
    window.live_picture("the first tab again", |_, picture| {
        shows_at(picture, (200.0, 400.0), BLUE)
    });
    let frozen = window.freeze();
    window.mark(
        frozen.id,
        MarkRequest::Region(CssRect {
            x: 1.0,
            y: 1.0,
            width: 50.0,
            height: 50.0,
        }),
    );
    let other = window.view().tabs.iter().find(|tab| tab.id != first);
    let other = other.unwrap().id.to_string();
    let refused = session.run(&["tab", "select", &other]);
    assert_eq!(error_code(&refused), "conflict");
    session.ask(&["evaluate", "1", "--tab", &other]);
    let tab = other.parse().unwrap();
    window.ask(Request::TabSelect { tab }).unwrap();
    window.live_picture("the second tab again", |_, picture| {
        shows_at(picture, (200.0, 400.0), WHITE)
    });
    let marks = session.ask(&["feedback", "list", "--prompt"]);
    assert_eq!(marks["result"]["annotations"].as_array().unwrap().len(), 1);
}

fn popups_of_links_and_frames(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/links"));
    let first = active_in(&session.status()).to_string();
    session.ask(&["click", "--selector", "#link"]);
    session.status_when("the loaded tab of the link", |status| {
        let is_loaded = status["result"]["load"]["state"] == "loaded";
        tabs_in(status).len() == 2 && is_loaded
    });
    assert_eq!(session.evaluate("location.pathname"), "/popup");
    session.ask(&["click", "--at", "100,150", "--tab", &first]);
    let status = session.status_when("the tab of the frame", |status| tabs_in(status).len() == 3);
    let tabs = status["result"]["tabs"].as_array().unwrap();
    for tab in &tabs[1..] {
        assert_eq!(tab["opener"].to_string(), first);
    }
}

fn popup_of_a_local_file(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/file-popup"));
    session.ask(&["click", "--selector", "#open"]);
    thread::sleep(Duration::from_secs(1));
    for (tab, _) in tabs_in(&session.status()) {
        let text = "document.documentElement.outerHTML";
        let said = session.run(&["evaluate", text, "--tab", &tab.to_string()]);
        assert_no_content_of_the_local_file(&said.json.to_string());
    }
}

fn too_many_popups(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/opener"));
    let opener = active_in(&session.status()).to_string();
    let click = ["click", "--selector", "#open", "--tab", &opener];
    for expected in 2..=10 {
        session.ask(&click);
        session.status_when("one more tab", |status| tabs_in(status).len() == expected);
    }
    session.ask(&click);
    let closed = format!("ポップアップを閉じました: {}", world.site.url("/popup"));
    until(LONG, "the notice of the popup", || {
        let listed = session.ask(&["console", "--tab", &opener]);
        listed.to_string().contains(&closed).then_some(())
    });
    assert_eq!(tabs_in(&session.status()).len(), 10);
    assert_eq!(error_code(&session.run(&["tab", "new"])), "too_large");
}

fn tabs_after_a_crash(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/one"));
    session.ask(&["tab", "new", &world.site.url("/second")]);
    let mut window = Window::open(session);
    kill(session.running().browser);
    session.status_when("two crashed tabs", |status| {
        let tabs = status["result"]["tabs"].as_array().unwrap();
        tabs.iter().all(|tab| tab["crashed"] == true)
    });
    window.ask(Request::Restart { browser: None }).unwrap();
    let status = session.status_when("two loaded tabs", |status| {
        let tabs = status["result"]["tabs"].as_array().unwrap();
        let is_back = |tab: &Value| tab["crashed"] == false && tab["load"]["state"] == "loaded";
        tabs.iter().all(is_back)
    });
    assert_eq!(status["page"]["tabs"][0]["title"], "/one");
    assert_eq!(status["page"]["tabs"][1]["title"], "/second");
}

fn tabs_in_another_browser(world: &World) {
    let session = &Session::in_a_worktree();
    session.open(&world.site.url("/one"));
    for _ in 0..4 {
        session.ask(&["tab", "new", &world.site.url("/second"), "--background"]);
    }
    let before = tabs_in(&session.status());
    let first = session.running().browser;
    let mut window = Window::open(session);
    let browser = Some(PathBuf::from(std::env::var_os(OVERRIDE_VARIABLE).unwrap()));
    window.ask(Request::Restart { browser }).unwrap();
    let status = session.status_when("five loaded tabs", |status| {
        let tabs = status["result"]["tabs"].as_array().unwrap();
        let is_loaded = |tab: &Value| tab["load"]["state"] == "loaded" && tab["crashed"] == false;
        session.running().browser != first && tabs.iter().all(is_loaded)
    });
    assert_eq!(tabs_in(&status), before);
}

fn ends_with_tabs(world: &World) {
    let (session, running) = opened(world);
    for _ in 0..3 {
        session.ask(&["tab", "new", &world.site.url("/second")]);
    }
    close_leaves_nothing(&session, &running);
}

fn animation(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/animation"));
    let mut window = Window::open(session);
    window.live_picture("the page", |_, picture| {
        shows_at(picture, (25.0, 25.0), RED)
    });
    window.frames.clear();
    session.evaluate("start()");
    let is_over = |picture: &Rgba| {
        shows_at(picture, (200.0, 400.0), GREEN) && shows_at(picture, (265.0, 25.0), RED)
    };
    window.live_picture("the final state", |_, picture| is_over(picture));
    let on_the_way = window
        .frames
        .iter()
        .filter(|(_, picture)| !is_over(picture));
    let on_the_way: Vec<_> = on_the_way.map(|(_, picture)| picture).collect();
    let is_white = |picture: &&Rgba| shows_at(picture, (200.0, 400.0), WHITE);
    assert!(on_the_way.iter().all(is_white));
    println!("e2e:   {} frames before the final one", on_the_way.len());
    assert!(window.frames.len() >= 3);
}

fn clicks_and_lookups(world: &World) {
    const ROUNDS: usize = 40;
    let session = &world.shared;
    session.open(&world.site.url("/"));
    let target = || Target::Selector("#save".into());
    let requests = [
        Request::Click {
            accept_dialog: None,
            target: target(),
            button: Button::Left,
            count: 1,
        },
        Request::Inspect { target: target() },
    ];
    let clients = requests.each_ref().map(|_| session.client());
    let at_once = &Barrier::new(requests.len());
    thread::scope(|scope| {
        for (request, mut client) in requests.iter().zip(clients) {
            scope.spawn(move || {
                let answers: Vec<_> = (0..ROUNDS)
                    .map(|_| {
                        at_once.wait();
                        client.request(request, LONG).map(|answer| answer.reply)
                    })
                    .collect();
                assert!(answers.iter().all(Result::is_ok), "{answers:?}");
            });
        }
    });
    assert_eq!(session.evaluate("window.presses.length"), ROUNDS);
}

fn unfreezes_for_another(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    let (mut first, mut second) = (Window::open(session), Window::open(session));
    second.live_picture("a live picture", |_, _| true);
    let frame = first.freeze();
    let is_shown = |view: &SessionView| view.frozen.as_ref().map(|shown| shown.id);
    second.until("the freeze of the other window", |window| {
        (is_shown(window.view()) == Some(frame.id)).then_some(())
    });
    drop(first);
    thread::sleep(Duration::from_millis(300));
    second.listen();
    assert_eq!(is_shown(second.view()), Some(frame.id));
    second.frames.clear();
    let target = second.view().target;
    assert_eq!(second.ask(Request::Unfreeze.at(target)), Ok(Reply::Done));
    second.until("the end of the freeze", |window| {
        window.view().frozen.is_none().then_some(())
    });
    second.live_picture("a live picture after the freeze", |_, _| true);
}

fn crashes(world: &World) {
    let session = Session::in_a_worktree();
    let reason_after = |what: &str| {
        let crashed = session.status_when(what, |status| {
            status["result"]["phase"]["state"] == "crashed"
        });
        crashed["page"]["crash_reason"].as_str().unwrap().to_owned()
    };
    session.open(&world.site.url("/"));
    let renderers = session.running().renderers();
    assert!(!renderers.is_empty());
    renderers.into_iter().for_each(kill);
    assert_eq!(
        reason_after("the crash of the page"),
        "ページがクラッシュしました"
    );
    session.open(&world.site.url("/"));
    kill(session.running().browser);
    let reason = reason_after("the end of the browser");
    assert!(reason.starts_with("ブラウザが終了しました"), "{reason}");
    assert!(reason.contains("シグナル 9"), "{reason}");
}

fn late_press(world: &World) {
    const PLACE: (f64, f64) = (150.0, 250.0);
    let session = &world.shared;
    session.open(&world.site.url("/old"));
    let mut window = Window::open(session);
    let is_the_old_page = |picture: &Rgba| shows_at(picture, PLACE, RED);
    window.live_picture("the old page", |_, picture| is_the_old_page(picture));
    let pressed = |path: &str| world.site.hits(path).len();
    let old = window.view().live;
    assert_eq!(window.press(old, PLACE), [Ok(Reply::Done), Ok(Reply::Done)]);
    until(LONG, "the press on the old page", || {
        (pressed("/pressed-old") == 1).then_some(())
    });

    session.ask(&["click", "--selector", "#go"]);
    window.until("the commit of the next page", |window| {
        (window.view().live > old).then_some(())
    });
    for refused in window.press(old, PLACE) {
        assert_eq!(refused.unwrap_err().code, ErrorCode::Conflict);
    }
    assert!(window.frames.iter().all(|(meta, _)| meta.live == old));
    let (meta, _) = window.live_picture("the new page", |_, picture| !is_the_old_page(picture));
    assert_eq!((pressed("/pressed-old"), pressed("/pressed-new")), (1, 0));
    assert_eq!(
        window.press(meta.live, PLACE),
        [Ok(Reply::Done), Ok(Reply::Done)]
    );
    until(LONG, "the press on the new page", || {
        (pressed("/pressed-new") == 1).then_some(())
    });
    assert_eq!(pressed("/pressed-old"), 1);
}

fn aimed_at_a_replaced_page(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/one"));
    let mut window = Window::open(session);
    let seen = window.view().target;
    session.open(&world.site.url("/two"));
    let reload = || Request::History {
        step: HistoryStep::Reload,
    };
    let refused = window.ask(reload().at(seen)).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(world.site.hits("/two").len(), 1);
    let now = window.until("the second page", |window| {
        let view = window.view();
        (view.url.ends_with("/two") && view.load == Load::Loaded).then_some(view.target)
    });
    window.ask(reload().at(now)).unwrap();
    until(LONG, "the reload", || {
        (world.site.hits("/two").len() == 2).then_some(())
    });
}

fn opened_twice(world: &World) {
    let session = &world.shared;
    session.open(&world.site.url("/"));
    let mut window = Window::open(session);
    let open = || Request::Open {
        url: world.site.url("/slow"),
        viewport: None,
    };
    for between in [0, 50, 150, 280, 450] {
        session.open(&world.site.url("/"));
        let first = window.link.request(open());
        thread::sleep(Duration::from_millis(between));
        let second = window.link.request(open());
        let [first, second] = [first, second]
            .map(|id| window.until("the answer to an open", |window| window.replies.remove(&id)));
        let is_replaced = |error: Error| error == replaced_by_another_open();
        assert!(first.err().is_none_or(is_replaced), "{between} ms");
        assert!(second.is_ok(), "{between} ms: {second:?}");
        let shown = session.status_when("the end of the load", |status| {
            let state = &status["result"]["load"]["state"];
            state == "failed" || (state == "loaded" && status["page"]["title"] == "Slow")
        });
        assert_eq!(shown["result"]["load"]["state"], "loaded", "{between} ms");
    }
}

fn ids_rise(world: &World) {
    let session = Session::in_a_worktree();
    let region = |number: u8| {
        MarkRequest::Region(CssRect {
            x: 10.0 * f64::from(number),
            y: 10.0,
            width: 50.0,
            height: 50.0,
        })
    };
    let mut given = Vec::new();
    session.open(&world.site.url("/"));
    let mut window = Window::open(&session);
    let frame = window.freeze().id;
    given.push(frame);
    for number in 1..=3 {
        given.push(window.mark(frame, region(number)).id);
    }
    session.ask(&["close"]);
    drop(window);

    let record = session.state().join("last-id");
    let last: u64 = fs::read_to_string(&record).unwrap().parse().unwrap();
    assert_eq!(given.iter().max(), Some(&last));
    let raised = last + DAY_IN_MS;
    fs::write(&record, raised.to_string()).unwrap();
    given.push(raised);

    session.open(&world.site.url("/"));
    let mut window = Window::open(&session);
    let frame = window.freeze().id;
    let mark = window.mark(frame, region(1)).id;
    for earlier in given {
        assert!(
            frame > earlier && mark > earlier,
            "{frame} {mark} {earlier}"
        );
    }
    assert_ne!(frame, mark);
}

fn opened(world: &World) -> (Session, Running) {
    let session = Session::in_a_worktree();
    session.open(&world.site.url("/"));
    let running = session.running();
    assert!(has_a_process(running.browser));
    (session, running)
}

fn close_leaves_nothing(session: &Session, running: &Running) {
    let deadline = Deadline::from_now(GONE_LIMIT);
    session.ask(&["close"]);
    sees_nothing_left(&deadline, session, running);
}

fn sees_nothing_left(deadline: &Deadline, session: &Session, running: &Running) {
    let took = deadline.sees_the_end_of(|| {
        let profiles = session.profiles().into_iter();
        let mut left = running.left();
        left.extend(profiles.map(|profile| profile.display().to_string()));
        left
    });
    println!("e2e:   nothing was left after {:.1} s", took.as_secs_f64());
}

fn ends_by_close(world: &World) {
    let (session, running) = opened(world);
    close_leaves_nothing(&session, &running);
    assert_eq!(session.status()["result"]["running"], false);
}

fn ends_without_host(world: &World) {
    let (session, running) = opened(world);
    let deadline = Deadline::from_now(GONE_LIMIT);
    kill(running.host);
    sees_nothing_left(&deadline, &session, &running);
}

fn ends_without_guard(world: &World) {
    let (session, running) = opened(world);
    let deadline = Deadline::from_now(GONE_LIMIT);
    kill(running.guard);
    sees_nothing_left(&deadline, &session, &running);
}

fn ends_without_both(world: &World) {
    let (session, running) = opened(world);
    let abandoned = session.profiles();
    let deadline = Deadline::from_now(GONE_LIMIT_WITHOUT_HOST_AND_GUARD);
    kill(running.guard);
    kill(running.host);
    let took = deadline.sees_the_end_of(|| running.left());
    println!(
        "e2e:   the browser was gone after {:.1} s",
        took.as_secs_f64()
    );
    session.open(&world.site.url("/"));
    assert!(abandoned.iter().all(|profile| !profile.exists()));
    close_leaves_nothing(&session, &session.running());
}
