#[path = "../../shared/appearance.rs"]
mod appearance;
#[path = "../../shared/keys.rs"]
mod keys;
#[path = "../../shared/chrome"]
mod chrome {
    pub mod controls;
    pub mod destructive;
    pub mod emphasis;
    pub mod header;
    pub mod look;
    pub mod status;
    pub mod tag;
    pub mod text;
}

mod ui;

use std::path::PathBuf;
use std::sync::Arc;

use noa_gpui_platform::{App, AppOptions, Headless, Screen};
use noa_gpui_scene::{ImageId, Size};
use noa_gpui_text::TextStore;
use web_preview::client::Link;
use web_preview::frame::Rgba;
use web_preview::host_noa;
use web_preview::paths;

use ui::mobile::MobilePreview;
use ui::panel::FarHost;
use ui::{CAN_SHOW_PAGES, Demo, MIN_WINDOW, WebPreview};

const USAGE: &str = "Usage: web-preview [--mobile] [--repo=PATH]\n       web-preview --far=SOCKET --host=NAME\n       web-preview --demo[=preview|debug|feedback|review|options|steps|raised|missing|crashed|failed] [--snapshot=PNG [--keys=SEQ] [--click=X,Y]] [--size=1280x860]\n       web-preview --mobile --demo[=preview|feedback|missing|failed] [--snapshot=PNG ...]\n\nPreviews a web page in an installed Chrome, Chromium, Edge or Brave, or with --mobile the screen of an iOS simulator or Android emulator.\nThe directory defaults to the current one; it names the session, and files open only inside its Git worktree.\n--far shows the session of another Mac, NAME, through the unix socket SOCKET, behind which `web-preview-control bridge --dir=PATH` runs there.\nNOA_WEB_PREVIEW_HOST_NOA then names the JSON file that says how to reach the Noa of NAME, {\"version\":1,\"socket\":SOCKET or null,\"token\":TOKEN or null}, both null while the line is down; pictures, files and agent panes go through it.\nDemos and snapshots start no browser.\n\n--keys=SEQ and --click=X,Y (logical px) send input before the snapshot, in command-line order: typed characters, <Enter> <Esc> <Space> <Tab> <S-Tab> <Up> <Down> <Left> <Right> <Backspace>, chords like <Cmd-K> <Cmd-Enter> (any other < is typed).";
const DEFAULT_SIZE: (u32, u32) = (1280, 860);
const LARGEST_SIZE: (u32, u32) = (3840, 2160);
const SNAPSHOT_SCALE: f32 = 2.0;

#[derive(Debug, PartialEq)]
struct Args {
    mobile: bool,
    repo: Option<PathBuf>,
    far: Option<PathBuf>,
    host: Option<String>,
    demo: Option<Demo>,
    snapshot: Option<PathBuf>,
    size: (u32, u32),
    help: bool,
    script: keys::Script,
}

fn parse_size(size: &str) -> Result<(u32, u32), String> {
    let smallest = (MIN_WINDOW.0 as u32, MIN_WINDOW.1 as u32);
    size.split_once('x')
        .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)))
        .filter(|(width, height)| {
            (smallest.0..=LARGEST_SIZE.0).contains(width)
                && (smallest.1..=LARGEST_SIZE.1).contains(height)
        })
        .ok_or_else(|| {
            format!(
                "--size takes WIDTHxHEIGHT between {}x{} and {}x{}: {size}",
                smallest.0, smallest.1, LARGEST_SIZE.0, LARGEST_SIZE.1
            )
        })
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        mobile: false,
        repo: None,
        far: None,
        host: None,
        demo: None,
        snapshot: None,
        size: DEFAULT_SIZE,
        help: false,
        script: keys::Script::default(),
    };
    for arg in args {
        if matches!(arg.as_str(), "--help" | "-h") {
            parsed.help = true;
        } else if arg == "--mobile" {
            parsed.mobile = true;
        } else if let Some(repo) = arg.strip_prefix("--repo=") {
            parsed.repo = Some(PathBuf::from(repo));
        } else if let Some(socket) = arg.strip_prefix("--far=") {
            parsed.far = Some(PathBuf::from(socket));
        } else if let Some(host) = arg.strip_prefix("--host=") {
            parsed.host = Some(host.trim().to_owned());
        } else if arg == "--demo" {
            parsed.demo = Some(Demo::Preview);
        } else if let Some(name) = arg.strip_prefix("--demo=") {
            parsed.demo = Some(Demo::named(name).ok_or_else(|| {
                format!(
                    "unknown demo {name}; use {}",
                    Demo::ALL.map(Demo::name).join(", ")
                )
            })?);
        } else if let Some(path) = arg.strip_prefix("--snapshot=") {
            parsed.snapshot = Some(PathBuf::from(path));
        } else if let Some(size) = arg.strip_prefix("--size=") {
            parsed.size = parse_size(size)?;
        } else if !parsed
            .script
            .arg(&arg)
            .map_err(|e| format!("{e}\n{USAGE}"))?
        {
            return Err(format!("unknown argument: {arg}\n{USAGE}"));
        }
    }
    if parsed.help {
        return Ok(parsed);
    }
    if parsed.mobile
        && !matches!(
            parsed.demo,
            None | Some(Demo::Preview | Demo::Feedback | Demo::Missing | Demo::Failed)
        )
    {
        return Err("--mobile has the demos preview, feedback, missing and failed only".into());
    }
    if parsed.repo.is_some() && parsed.demo.is_some() {
        return Err("--repo and --demo cannot be combined".into());
    }
    if parsed
        .repo
        .as_ref()
        .is_some_and(|path| path.as_os_str().is_empty())
    {
        return Err("--repo cannot be empty".into());
    }
    if parsed.far.is_some() && (parsed.repo.is_some() || parsed.demo.is_some() || parsed.mobile) {
        return Err("--far cannot be combined with --repo, --demo or --mobile".into());
    }
    if parsed.far.is_some() != parsed.host.is_some() {
        return Err("--far and --host are given together".into());
    }
    let is_empty = |path: &PathBuf| path.as_os_str().is_empty();
    if parsed.far.as_ref().is_some_and(is_empty) {
        return Err("--far cannot be empty".into());
    }
    if parsed.host.as_ref().is_some_and(String::is_empty) {
        return Err("--host cannot be empty".into());
    }
    parsed.script.needs_snapshot(keys::Shot {
        snapshot: parsed.snapshot.is_some(),
        demo: parsed.demo.is_some(),
    })?;
    if parsed.snapshot.is_some() && parsed.demo.is_none() {
        return Err("--snapshot requires --demo; no browser is started for a snapshot".into());
    }
    Ok(parsed)
}

fn main() -> Result<(), String> {
    if appearance::run_if_requested()? {
        return Ok(());
    }
    let args = parse(std::env::args().skip(1))?;
    if args.help {
        println!("{USAGE}");
        return Ok(());
    }
    let name = match args.mobile {
        true => ui::mobile::TITLE,
        false => ui::SCREEN_NAME,
    };
    let options = AppOptions {
        title: match &args.host {
            Some(host) => ui::title_with(host),
            None => format!("Noa · {name}"),
        },
        size: (f64::from(args.size.0), f64::from(args.size.1)),
        min_size: Some(MIN_WINDOW),
        ..AppOptions::new(format!("Noa {name}"))
    };
    if let (true, Some(demo)) = (args.mobile, args.demo) {
        let mut text = TextStore::new(Default::default());
        let screen = MobilePreview::demo(demo, &mut text);
        return match args.snapshot {
            Some(path) => snapshot(screen, &args.script, args.size, &path),
            None => App::new(options, move |_| Box::new(screen.in_a_window()))
                .run()
                .map_err(|e| e.to_string()),
        };
    }
    if let Some(demo) = args.demo {
        let screen = WebPreview::demo(demo);
        return match args.snapshot {
            Some(path) => snapshot(screen, &args.script, args.size, &path),
            None => App::new(options, move |_| Box::new(screen))
                .run()
                .map_err(|e| e.to_string()),
        };
    }
    if let (Some(socket), Some(host)) = (args.far, args.host) {
        return App::new(options, move |setup| {
            let waker = setup.waker.clone();
            let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || waker.wake());
            let link = Box::new(Link::far(socket, wake.clone()));
            let noa = std::env::var_os(host_noa::VARIABLE).filter(|file| !file.is_empty());
            let host = FarHost::reached_by(host, noa.map(PathBuf::from));
            Box::new(WebPreview::far(host, link, CAN_SHOW_PAGES, wake))
        })
        .run()
        .map_err(|e| e.to_string());
    }
    let directory = match args.repo {
        Some(directory) => directory,
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let identity = paths::identity_of(&directory).map_err(|e| e.to_string())?;
    App::new(options, move |setup| {
        let waker = setup.waker.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || waker.wake());
        if args.mobile {
            return Box::new(MobilePreview::live(identity, wake));
        }
        let link = Link::open(identity.clone(), wake.clone());
        let link = Box::new(link);
        Box::new(WebPreview::live(&identity, link, CAN_SHOW_PAGES, wake))
    })
    .run()
    .map_err(|e| e.to_string())
}

trait Pictured: Screen {
    fn picture(&self) -> Option<Rgba>;
    fn show_uploaded(&mut self, picture: ImageId);
}

impl Pictured for WebPreview {
    fn picture(&self) -> Option<Rgba> {
        self.picture()
    }

    fn show_uploaded(&mut self, picture: ImageId) {
        self.show_uploaded(picture);
    }
}

impl Pictured for MobilePreview {
    fn picture(&self) -> Option<Rgba> {
        self.picture().map(Arc::unwrap_or_clone)
    }

    fn show_uploaded(&mut self, picture: ImageId) {
        self.show_uploaded(picture);
    }
}

fn snapshot(
    mut screen: impl Pictured,
    script: &keys::Script,
    size: (u32, u32),
    path: &std::path::Path,
) -> Result<(), String> {
    let mut renderer = Headless::software();
    let mut text = TextStore::new(Default::default());
    script.run(
        &mut screen,
        &mut text,
        Size::new(size.0 as f32, size.1 as f32),
    );
    if let Some(picture) = screen.picture() {
        let uploaded = renderer.create_image(picture.width, picture.height, &picture.pixels);
        screen.show_uploaded(uploaded);
    }
    renderer
        .render_screen(&mut screen, &mut text, size, SNAPSHOT_SCALE)
        .map_err(|e| e.to_string())?
        .save_png(path)
        .map_err(|e| e.to_string())?;
    println!("wrote {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(input: &[&str]) -> Result<Args, String> {
        parse(input.iter().map(|s| s.to_string()))
    }

    #[test]
    fn a_directory_is_optional_and_never_joined_with_a_demo() {
        assert_eq!(args(&[]).unwrap().repo, None);
        assert_eq!(
            args(&["--repo=/repo with spaces/日本語"]).unwrap().repo,
            Some(PathBuf::from("/repo with spaces/日本語"))
        );
        assert!(args(&["--repo="]).is_err());
        assert!(args(&["--repo=.", "--demo"]).is_err());
        assert!(args(&["repo"]).is_err());
        assert!(args(&["--help"]).unwrap().help);
    }

    #[test]
    fn a_far_window_needs_its_host_and_goes_with_nothing_local() {
        let far = args(&["--far=/run/far.sock", "--host=studio"]).unwrap();
        assert_eq!(far.far, Some(PathBuf::from("/run/far.sock")));
        assert_eq!(far.host.as_deref(), Some("studio"));
        for refused in [
            &["--far=/run/far.sock"][..],
            &["--host=studio"],
            &["--far=", "--host=studio"],
            &["--far=/run/far.sock", "--host="],
            &["--far=/run/far.sock", "--host= "],
            &["--far=/run/far.sock", "--host=studio", "--repo=."],
            &["--far=/run/far.sock", "--host=studio", "--demo"],
            &["--far=/run/far.sock", "--host=studio", "--mobile"],
            &["--repo=.", "--host=studio"],
            &["--far=/run/far.sock", "--host=studio", "--snapshot=x.png"],
        ] {
            assert!(args(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_demo_is_chosen_by_name() {
        assert_eq!(args(&["--demo"]).unwrap().demo, Some(Demo::Preview));
        for (name, demo) in [
            ("preview", Demo::Preview),
            ("debug", Demo::Debug),
            ("feedback", Demo::Feedback),
            ("review", Demo::Review),
            ("options", Demo::Options),
            ("steps", Demo::Steps),
            ("raised", Demo::Raised),
            ("missing", Demo::Missing),
            ("crashed", Demo::Crashed),
            ("failed", Demo::Failed),
        ] {
            assert_eq!(args(&[&format!("--demo={name}")]).unwrap().demo, Some(demo));
        }
        assert!(args(&["--demo=other"]).unwrap_err().contains("feedback"));
    }

    #[test]
    fn the_mobile_window_has_demos_of_its_own() {
        assert!(args(&["--mobile", "--repo=."]).unwrap().mobile);
        assert!(!args(&["--repo=."]).unwrap().mobile);
        assert!(args(&["--mobile", "--demo=feedback"]).is_ok());
        assert!(args(&["--mobile", "--demo=debug"]).is_err());
    }

    #[test]
    fn a_snapshot_never_opens_a_live_session() {
        assert!(args(&["--snapshot=out.png"]).is_err());
        assert!(args(&["--repo=.", "--snapshot=out.png"]).is_err());
        assert!(args(&["--demo=failed", "--snapshot=out.png"]).is_ok());
    }

    #[test]
    fn a_size_stays_within_its_limits() {
        assert_eq!(
            args(&["--demo", "--size=900x700"]).unwrap().size,
            (900, 700)
        );
        for size in ["1x1", "999999x700", "900", "900x", "x"] {
            assert!(
                args(&["--demo", &format!("--size={size}")]).is_err(),
                "{size}"
            );
        }
    }

    #[test]
    fn scripted_input_needs_a_demo_snapshot() {
        for script in ["--keys=<Tab><Space>", "--click=10,10"] {
            assert!(args(&["--demo", "--snapshot=x.png", script]).is_ok());
            assert!(args(&["--demo", script]).is_err());
            assert!(args(&["--repo=.", "--snapshot=x.png", script]).is_err());
        }
    }
}
