//! The competition widget's binary: the noa-gpui window over the library's
//! model, engine, store and comparison viewer, fed by the live layer.

#[path = "../../shared/appearance.rs"]
mod appearance;
#[path = "../../shared/keys.rs"]
mod keys;
#[path = "../../shared/chrome"]
mod chrome {
    pub mod alert;
    pub mod controls;
    pub mod destructive;
    pub mod emphasis;
    pub mod header;
    pub mod link;
    pub mod look;
    pub mod readonly;
    pub mod status;
    pub mod tag;
    pub mod text;
    pub mod toast;
}

mod demo;
mod installed;
mod live;
#[path = "live"]
mod session {
    pub mod ipc;
    pub mod runner;
}
mod ui;

use std::path::PathBuf;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use noa_gpui_platform::{App, AppOptions, Headless, Screen};
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use crate::live::{Link, Snapshot};
use crate::ui::Competition;

const USAGE: &str = "usage: competition [--demo [--start | --held | --judges] | --session=DIR] \
                     [--snapshot=FILE.png [--size=WxH] [--keys=SEQ] [--click=X,Y]]\n       \
                     competition --check=ENTRY_DIR [--out=DIR]\n  \
                     the live competition by default; \
                     --demo shows a canned multi-round competition \
                     (--start: the demo's start view, with past competitions; \
                     --held: held after its last judged round; \
                     --judges: scored by a panel of three judges); \
                     --session shows the competition stored in DIR \
                     (<data>/noa/competitions/comp-*) read-only; \
                     --check runs the snapshot check a submission gets (viewer copy, \
                     screenshots, manifest) on ENTRY_DIR\n  --keys=SEQ and --click=X,Y (logical px) send input before the snapshot, in command-line order: typed characters, <Enter> <Esc> <Space> <Tab> <S-Tab> <Up> <Down> <Left> <Right> <Backspace>, chords like <Cmd-K> <Cmd-Enter> (any other < is typed)";
const DEFAULT_SIZE: (u32, u32) = (1440, 900);
const SNAPSHOT_SCALE: f32 = 2.0;
const FIRST_SNAPSHOT_WAIT: Duration = Duration::from_secs(3);

fn title(
    var: impl Fn(&str) -> Option<String>,
    system: impl FnOnce() -> Option<String>,
) -> &'static str {
    let tag = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|key| var(key).filter(|value| !value.is_empty()))
        .or_else(system);
    match tag {
        Some(tag) if tag.starts_with("ja") => "Noa · コンペティション",
        _ => "Noa · Competition",
    }
}

#[cfg(target_os = "macos")]
fn system_language() -> Option<String> {
    objc2_foundation::NSLocale::preferredLanguages()
        .firstObject()
        .map(|tag| tag.to_string())
}

#[cfg(not(target_os = "macos"))]
fn system_language() -> Option<String> {
    None
}

/// The window title. Off macOS, winit draws the title bar itself on Wayland
/// (GNOME) with a single font and no glyph fallback, so a Japanese title shows
/// as boxes there: it stays English.
fn window_title() -> &'static str {
    if cfg!(target_os = "macos") {
        title(|key| std::env::var(key).ok(), system_language)
    } else {
        "Noa · Competition"
    }
}

fn options() -> AppOptions {
    AppOptions {
        title: window_title().into(),
        size: (1440.0, 900.0),
        min_size: Some(ui::MIN_WINDOW),
        ..AppOptions::new("Noa Competition")
    }
}

fn parse_size(arg: &str) -> Result<(u32, u32), String> {
    let bad = || format!("bad size {arg:?}, expected WxH\n{USAGE}");
    let (w, h) = arg.split_once('x').ok_or_else(bad)?;
    match (w.parse::<u32>(), h.parse::<u32>()) {
        (Ok(w), Ok(h)) if (1..=4096).contains(&w) && (1..=4096).contains(&h) => Ok((w, h)),
        _ => Err(bad()),
    }
}

fn first_live_snapshot() -> Result<Snapshot, String> {
    let channel = live::start(|| {});
    let until = Instant::now() + FIRST_SNAPSHOT_WAIT;
    let mut reason = "Noa から 3 秒以内に応答がありません".to_owned();
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match channel.snapshots.recv_timeout(left) {
            Ok(snapshot) if snapshot.session.is_none() => return Ok(snapshot),
            Ok(snapshot) => match &snapshot.link {
                Link::Live => return Ok(snapshot),
                Link::Down(why) => reason.clone_from(why),
                Link::Connecting => {}
            },
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                return Err(reason);
            }
        }
    }
}

fn render_snapshot(
    path: &PathBuf,
    screen: &mut dyn Screen,
    size: (u32, u32),
    script: &keys::Script,
) -> Result<(), String> {
    let mut headless = Headless::new_or_software();
    let mut text = TextStore::new(Default::default());
    let viewport = Size::new(size.0 as f32, size.1 as f32);
    script.run(screen, &mut text, viewport);
    headless
        .render_screen(screen, &mut text, size, SNAPSHOT_SCALE)
        .map_err(|e| e.to_string())?
        .save_png(path)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// `--check`: the snapshot check a submission gets, run on an entry directory.
fn run_check(entry: &std::path::Path, out: Option<PathBuf>) -> Result<(), String> {
    let name = entry
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "entry".to_owned());
    let out =
        out.unwrap_or_else(|| std::env::temp_dir().join(format!("noa-competition-check-{name}")));
    let inspection = competition::check::check_entry(entry, &out)
        .map_err(|e| format!("check {}: {e}", entry.display()))?;
    println!("manifest: {}", inspection.manifest.display());
    if let Some(preview) = &inspection.preview {
        println!("viewer copy: {}", preview.page.display());
    }
    for shot in inspection.shots.iter().flatten() {
        println!("screenshot: {}", shot.display());
    }
    for problem in inspection.problems() {
        println!("problem: {problem}");
    }
    Ok(())
}

fn main() -> Result<(), String> {
    if appearance::run_if_requested()? {
        return Ok(());
    }
    let mut snapshot_path = None;
    let mut demo = false;
    let mut size = DEFAULT_SIZE;
    let mut script = keys::Script::default();
    let mut check_entry = None;
    let mut check_out = None;
    let mut session_dir = None;
    let mut start_view = false;
    let mut held = false;
    let mut judges = false;

    for arg in std::env::args().skip(1) {
        if let Some(path) = arg.strip_prefix("--check=") {
            check_entry = Some(PathBuf::from(path));
        } else if let Some(path) = arg.strip_prefix("--out=") {
            check_out = Some(PathBuf::from(path));
        } else if let Some(path) = arg.strip_prefix("--snapshot=") {
            snapshot_path = Some(PathBuf::from(path));
        } else if script.arg(&arg).map_err(|e| format!("{e}\n{USAGE}"))? {
            // --keys / --click
        } else if let Some(raw) = arg.strip_prefix("--size=") {
            size = parse_size(raw)?;
        } else if let Some(dir) = arg.strip_prefix("--session=") {
            // The log's reply paths are absolute; so is what is checked
            // against them and written next.
            session_dir =
                Some(std::path::absolute(dir).map_err(|e| format!("--session={dir}: {e}"))?);
        } else if arg == "--demo" {
            demo = true;
        } else if arg == "--start" {
            start_view = true;
        } else if arg == "--held" {
            held = true;
        } else if arg == "--judges" {
            judges = true;
        } else if arg == "--help" || arg == "-h" {
            println!("{USAGE}");
            return Ok(());
        } else {
            return Err(format!("unknown option {arg:?}\n{USAGE}"));
        }
    }

    if let Some(entry) = check_entry {
        return run_check(&entry, check_out);
    }
    if (start_view || held || judges) && !demo {
        return Err(format!("--start, --held and --judges need --demo\n{USAGE}"));
    }
    let views = [start_view, held, judges];
    if views.into_iter().filter(|on| *on).count() > 1 {
        return Err(format!(
            "--start, --held and --judges do not go together\n{USAGE}"
        ));
    }
    if demo && session_dir.is_some() {
        return Err(format!("--demo and --session do not go together\n{USAGE}"));
    }

    script
        .needs_snapshot(keys::Shot {
            snapshot: snapshot_path.is_some(),
            demo,
        })
        .map_err(|e| format!("{e}\n{USAGE}"))?;
    if let Some(path) = snapshot_path {
        let mut screen = if demo && start_view {
            Competition::demo_start()
        } else if demo && held {
            Competition::demo_held()
        } else if demo && judges {
            Competition::demo_panel()
        } else if demo {
            Competition::demo()
        } else if let Some(dir) = &session_dir {
            Competition::stored(dir)?
        } else {
            Competition::of_snapshot(first_live_snapshot()?)
        };
        render_snapshot(&path, &mut screen, size, &script)?;
        println!("wrote {}", path.display());
        return Ok(());
    }

    if let Some(dir) = &session_dir {
        // Fails here, before a window opens, on a log that cannot be read.
        competition::store::read_session(dir)
            .map_err(|e| format!("{} を開けません: {e}", dir.display()))?;
    }
    App::new(options(), move |setup| {
        if demo && start_view {
            return Box::new(Competition::demo_start());
        }
        if demo && held {
            return Box::new(Competition::demo_held());
        }
        if demo && judges {
            return Box::new(Competition::demo_panel());
        }
        if demo {
            return Box::new(Competition::demo());
        }
        let waker = setup.waker.clone();
        let channel = live::start(move || waker.wake());
        let waker = setup.waker.clone();
        let installed = installed::spawn(move || waker.wake());
        match &session_dir {
            Some(dir) => Box::new(Competition::live_stored(channel, installed, dir)),
            None => Box::new(Competition::live(channel, installed)),
        }
    })
    .run()
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_follows_the_locale() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            title(env(&[("LANG", "ja_JP.UTF-8")]), || None),
            "Noa · コンペティション"
        );
        assert_eq!(
            title(env(&[("LANG", "en_US.UTF-8")]), || None),
            "Noa · Competition"
        );
    }

    #[test]
    fn sizes_parse_correctly() {
        assert_eq!(parse_size("1280x800"), Ok((1280, 800)));
        assert!(parse_size("0x800").is_err());
    }
}
