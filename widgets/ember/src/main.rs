//! Ember's native window is a client of the durable, separately owned service.

#[path = "../../shared/appearance.rs"]
mod appearance;
#[path = "../../shared/keys.rs"]
mod keys;
#[path = "../../shared/chrome"]
mod chrome {
    pub mod controls;
    pub mod destructive;
    pub mod emphasis;
    pub mod look;
    pub mod status;
    pub mod tag;
    pub mod text;
}
mod demo;
mod ui;

use std::path::PathBuf;
use std::sync::Arc;

use noa_gpui_platform::{App, AppOptions, Headless};
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

const DEFAULT_SIZE: (u32, u32) = (1120, 780);
const MIN_SIZE: (u32, u32) = (720, 640);
const USAGE: &str = "Usage: ember [--repo=PATH]\n       ember --demo[=welcome|conversation|requests|memory|settings|error|change|delegated|attention] [--snapshot=PNG [--keys=SEQ] [--click=X,Y]] [--size=1120x780]\n\nA personal assistant window for Noa.\nDemos and snapshots never start the service, read projects, or start an agent.\n--widget-settings opens the shared widget appearance settings.\n\n--keys=SEQ and --click=X,Y (logical px) send input before the snapshot, in command-line order: typed characters, <Enter> <Esc> <Space> <Tab> <S-Tab> <Up> <Down> <Left> <Right> <Backspace>, chords like <Cmd-K> <Cmd-Enter> (any other < is typed).";

#[derive(Debug, PartialEq)]
struct Args {
    repo: Option<PathBuf>,
    demo: Option<String>,
    snapshot: Option<PathBuf>,
    size: (u32, u32),
    service: bool,
    data_dir: Option<PathBuf>,
    help: bool,
    script: keys::Script,
}

fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        repo: None,
        demo: None,
        snapshot: None,
        size: DEFAULT_SIZE,
        service: false,
        data_dir: None,
        help: false,
        script: keys::Script::default(),
    };
    let mut size_set = false;
    for argument in arguments {
        if matches!(argument.as_str(), "--help" | "-h") {
            parsed.help = true;
        } else if let Some(path) = argument.strip_prefix("--repo=") {
            if path.is_empty() || parsed.repo.is_some() {
                return Err("--repo requires one nonempty path".into());
            }
            parsed.repo = Some(PathBuf::from(path));
        } else if argument == "--demo" || argument.starts_with("--demo=") {
            if parsed.demo.is_some() {
                return Err("--demo may be specified once".into());
            }
            let kind = argument.strip_prefix("--demo=").unwrap_or("conversation");
            if !demo::KINDS.contains(&kind) {
                return Err(
                    "unknown demo; use welcome, conversation, requests, memory, settings, error, change, delegated or attention"
                        .into(),
                );
            }
            parsed.demo = Some(kind.into());
        } else if parsed
            .script
            .arg(&argument)
            .map_err(|e| format!("{e}\n{USAGE}"))?
        {
            // --keys / --click
        } else if let Some(path) = argument.strip_prefix("--snapshot=") {
            if path.is_empty() || parsed.snapshot.is_some() {
                return Err("--snapshot requires one nonempty path".into());
            }
            parsed.snapshot = Some(PathBuf::from(path));
        } else if let Some(size) = argument.strip_prefix("--size=") {
            if size_set {
                return Err("--size may be specified once".into());
            }
            let (width, height) = size.split_once('x').ok_or("--size requires WIDTHxHEIGHT")?;
            parsed.size = (
                width.parse().map_err(|_| "invalid width")?,
                height.parse().map_err(|_| "invalid height")?,
            );
            if !(MIN_SIZE.0..=3840).contains(&parsed.size.0)
                || !(MIN_SIZE.1..=2160).contains(&parsed.size.1)
            {
                return Err("size must be between 720x640 and 3840x2160".into());
            }
            size_set = true;
        } else if argument == "--service" {
            if parsed.service {
                return Err("--service may be specified once".into());
            }
            parsed.service = true;
        } else if let Some(path) = argument.strip_prefix("--data-dir=") {
            if path.is_empty() || parsed.data_dir.is_some() || !PathBuf::from(path).is_absolute() {
                return Err("--data-dir requires one absolute path".into());
            }
            parsed.data_dir = Some(PathBuf::from(path));
        } else {
            return Err(format!("unknown argument: {argument}\n{USAGE}"));
        }
    }
    if parsed.help {
        return Ok(parsed);
    }
    if parsed.demo.is_some() && parsed.repo.is_some() {
        return Err("--demo cannot read a live --repo".into());
    }
    if parsed.snapshot.is_some() && parsed.demo.is_none() {
        return Err("--snapshot requires --demo".into());
    }
    parsed.script.needs_snapshot(keys::Shot {
        snapshot: parsed.snapshot.is_some(),
        demo: parsed.demo.is_some(),
    })?;
    if size_set && parsed.demo.is_none() {
        return Err("--size requires --demo".into());
    }
    if parsed.service
        && (parsed.repo.is_some() || parsed.demo.is_some() || parsed.snapshot.is_some() || size_set)
    {
        return Err("--service cannot be combined with window or preview options".into());
    }
    if parsed.service != parsed.data_dir.is_some() {
        return Err(
            "internal --service mode requires --data-dir, and only service mode accepts it".into(),
        );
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
    if args.service {
        let root = args.data_dir.ok_or("service data directory missing")?;
        let backend = ember::agent::NoaAgentBackend::new(root.clone())?;
        return ember::service::run(root, Arc::new(backend));
    }
    let options = AppOptions {
        title: "Noa · エンバー".into(),
        size: (args.size.0 as f64, args.size.1 as f64),
        min_size: Some((MIN_SIZE.0 as f64, MIN_SIZE.1 as f64)),
        ..AppOptions::new("Noa Ember")
    };
    if let Some(kind) = args.demo {
        if let Some(path) = args.snapshot {
            let mut renderer = Headless::software();
            let avatar = ui::avatar::Avatar::upload(|width, height, rgba| {
                Some(renderer.create_image(width, height, rgba))
            });
            let mut screen = ui::EmberScreen::demo(&kind, avatar);
            let mut text = TextStore::new(Default::default());
            args.script.run(
                &mut screen,
                &mut text,
                Size::new(args.size.0 as f32, args.size.1 as f32),
            );
            renderer
                .render_screen(&mut screen, &mut text, args.size, 2.0)
                .map_err(|error| error.to_string())?
                .save_png(&path)
                .map_err(|error| error.to_string())?;
            println!("wrote {}", path.display());
            return Ok(());
        }
        return App::new(options, move |setup| {
            let avatar = ui::avatar::Avatar::upload_to_gpu(setup);
            Box::new(ui::EmberScreen::demo(&kind, avatar))
        })
        .run()
        .map_err(|error| error.to_string());
    }
    let root = ember::client::default_root()?;
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    App::new(options, move |setup| {
        let waker = setup.waker.clone();
        Box::new(ui::EmberScreen::live(
            root,
            executable,
            args.repo,
            Arc::new(move || waker.wake()),
            ui::avatar::Avatar::upload_to_gpu(setup),
        ))
    })
    .run()
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Result<Args, String> {
        parse(values.iter().map(|value| (*value).into()))
    }

    #[test]
    fn projectless_startup_is_supported() {
        assert!(args(&[]).unwrap().repo.is_none());
        assert!(args(&["--repo=/work/noa"]).is_ok());
        assert!(args(&["--repo="]).is_err());
    }

    #[test]
    fn every_offline_mode_rejects_live_inputs_before_initialization() {
        for kind in demo::KINDS {
            assert!(args(&[&format!("--demo={kind}"), "--snapshot=x.png"]).is_ok());
            assert!(args(&[&format!("--demo={kind}"), "--repo=/work"]).is_err());
            assert!(args(&[&format!("--demo={kind}"), "--service", "--data-dir=/data"]).is_err());
        }
        assert!(args(&["--snapshot=x.png"]).is_err());
        assert!(args(&["--demo=unknown"]).is_err());
        assert!(args(&["--demo", "--size=720x640"]).is_ok());
        assert!(args(&["--demo", "--size=719x640"]).is_err());
        assert!(args(&["--demo", "--size=99999x99999"]).is_err());
    }

    #[test]
    fn internal_service_arguments_do_not_accept_window_actions() {
        assert!(args(&["--service", "--data-dir=/data/ember"]).is_ok());
        assert!(args(&["--service"]).is_err());
        assert!(args(&["--data-dir=/data/ember"]).is_err());
        assert!(args(&["--service", "--data-dir=relative"]).is_err());
        assert!(args(&["--service", "--data-dir=/data", "--repo=/work"]).is_err());
        assert!(args(&["--service", "--data-dir=/data", "--snapshot=x.png"]).is_err());
    }

    #[test]
    fn scripted_input_needs_demo_data() {
        // A live or stored screen could act on a running Noa or the
        // person's files: --keys and --click are refused there.
        for script in ["--keys=<Tab><Space>", "--click=10,10"] {
            for live in [&[][..], &["--repo=/work"]] {
                let mut list = live.to_vec();
                list.extend(["--snapshot=x.png", script]);
                assert!(args(&list).is_err(), "{list:?}");
            }
            assert!(
                args(&["--demo", "--snapshot=x.png", script]).is_ok(),
                "{script}"
            );
        }
    }
}
