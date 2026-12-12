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
}

mod dashboard;
mod fleet;
mod handoff;
mod instruction;
mod live;
mod repo_browser;

use std::path::PathBuf;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use noa_gpui_platform::{App, AppOptions, Headless, Screen};
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use crate::dashboard::{Dashboard, PrefsStore, Tab};
use crate::fleet::Grouping;
use crate::live::{Link, Snapshot};

const USAGE: &str = "usage: agent-dashboard [--demo | --demo-closed] [--group=parent|agent|model|none] \
                     [--tab=ops|analytics|map|timeline] [--filter=QUERY] [--prefs=FILE] \
                     [--snapshot=FILE.png [--size=WxH] [--keys=SEQ] [--click=X,Y]]\n  \
                     --group, --tab, --filter: the initial grouping, tab and filter query \
                     (e.g. 'parent:release -state:done'), over the saved view; \
                     --prefs: where the view is saved and restored (default \
                     <data-dir>/noa/agent-dashboard/view.json; a snapshot keeps none \
                     unless given); \
                     --size: snapshot size in logical pixels (default 1440x900; at most \
                     4096 a side and about 8.3 million pixels, e.g. 3840x2160); \
                     --keys, --click: input sent before the snapshot, in order, e.g. \
                     'jj/codex<Enter>' or --click=120,48 (named keys <Enter> <Esc> <Space> \
                     <Tab> <S-Tab> <Up> <Down> <Left> <Right> <Backspace>; chords <Cmd-K> \
                     <Cmd-Enter>; any other < is typed)\n  \
                     live data from the running Noa's control server by default; \
                     --demo shows canned data, --demo-closed with two closed workers";
const DEFAULT_SIZE: (u32, u32) = (1440, 900);
/// The smallest window every helper works at (docs/WIDGET_USABILITY.md).
const MIN_SIZE: (f64, f64) = (720.0, 640.0);
const SNAPSHOT_SCALE: f32 = 2.0;
/// How long `--snapshot` waits for the live feed's first snapshot.
const FIRST_SNAPSHOT_WAIT: Duration = Duration::from_secs(3);

/// The window title in the person's language: Japanese where the locale is
/// Japanese, English anywhere else. The locale variables in POSIX order
/// (`LC_ALL`, `LC_MESSAGES`, `LANG`: the first one set wins), else the
/// system's preferred language, as Noa's own board decides
/// (`noa-app` `ctl/board.rs` `Lang::from_locale`).
fn title(
    var: impl Fn(&str) -> Option<String>,
    system: impl FnOnce() -> Option<String>,
) -> &'static str {
    let tag = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|key| var(key).filter(|value| !value.is_empty()))
        .or_else(system);
    match tag {
        Some(tag) if tag.starts_with("ja") => "Noa · エージェント運用ダッシュボード",
        _ => "Noa · Agent Operations Dashboard",
    }
}

/// The first of the person's preferred languages, as a BCP 47 tag (`ja-JP`).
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

fn options() -> AppOptions {
    AppOptions {
        title: title(|key| std::env::var(key).ok(), system_language).into(),
        size: (1440.0, 900.0),
        min_size: Some(MIN_SIZE),
        ..AppOptions::new("Noa Agent Dashboard")
    }
}

/// Largest side of the render target in physical pixels: WebGPU's
/// guaranteed `max_texture_dimension_2d`. noa-gpui-render-wgpu 0.2.1
/// (`gpu::required_limits`) asks the device for the adapter's own texture
/// limit (16384 on Apple GPUs), so this holds on any adapter that meets
/// WebGPU's minimum.
const MAX_SIDE_PX: u64 = 8192;

/// The largest buffer the renderer's device allows: noa-gpui-render-wgpu
/// 0.2.1 starts from wgpu's `Limits::downlevel_webgl2_defaults()`, whose
/// `max_buffer_size` is 256 MiB, and raises only the texture sizes
/// (`using_resolution`). A GPU snapshot reads the whole frame back into one
/// such buffer (`OffscreenRenderer::render`): a larger one panics in wgpu.
const DEVICE_BUFFER_MAX: u64 = 256 << 20;

/// What a snapshot's readback may take: half the device's limit, for
/// margin. The CPU renderer (when there is no GPU) holds the frame as four
/// `f32` per pixel, four times the readback (at most 512 MiB here), and its
/// RGBA result as much again as the readback. 3840x2160 needs 127 MiB.
const READBACK_BUDGET: u64 = DEVICE_BUFFER_MAX / 2;

/// A snapshot of `size` logical pixels as the renderer allocates it: its
/// physical size (`SNAPSHOT_SCALE` times, rounded as the platform rounds a
/// viewport) and the bytes of its GPU readback buffer, whose rows are padded
/// to wgpu's 256-byte copy alignment. Each side is checked before the
/// product is taken, so the product cannot overflow.
fn render_size(size: (u32, u32)) -> Result<((u64, u64), u64), String> {
    let side = |n: u32| (n as f32 * SNAPSHOT_SCALE).round() as u64;
    let (width, height) = (side(size.0), side(size.1));
    if width > MAX_SIDE_PX || height > MAX_SIDE_PX {
        return Err(format!(
            "a {width}x{height} px render target is more than {MAX_SIDE_PX} px a side"
        ));
    }
    const ALIGN: u64 = 256;
    let row = (width * 4).div_ceil(ALIGN) * ALIGN;
    let bytes = row * height;
    if bytes > READBACK_BUDGET {
        return Err(format!(
            "a {width}x{height} px render target needs {} MiB, more than {} MiB",
            bytes.div_ceil(1 << 20),
            READBACK_BUDGET >> 20
        ));
    }
    Ok(((width, height), bytes))
}

/// `"1100x700"` as (1100, 700): each side at least 1, and a snapshot the
/// renderer can allocate (`render_size`).
fn parse_size(arg: &str) -> Result<(u32, u32), String> {
    let bad = || format!("bad size {arg:?}, expected WxH\n{USAGE}");
    let (w, h) = arg.split_once('x').ok_or_else(bad)?;
    let size = match (w.parse::<u32>(), h.parse::<u32>()) {
        (Ok(w), Ok(h)) if w >= 1 && h >= 1 => (w, h),
        _ => return Err(bad()),
    };
    render_size(size).map_err(|why| format!("size {arg:?} is too large: {why}\n{USAGE}"))?;
    Ok(size)
}

fn snapshot(
    path: &PathBuf,
    screen: &mut dyn Screen,
    size: (u32, u32),
    script: keys::Script,
) -> Result<(), String> {
    let mut headless = Headless::new_or_software();
    let mut text = TextStore::new(Default::default());
    script.run(screen, &mut text, Size::new(size.0 as f32, size.1 as f32));
    headless
        .render_screen(screen, &mut text, size, SNAPSHOT_SCALE)
        .map_err(|e| e.to_string())?
        .save_png(path)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// The live feed's first snapshot with a connection, or why none came.
fn first_live_snapshot() -> Result<Snapshot, String> {
    let channel = live::start(|| {});
    let until = Instant::now() + FIRST_SNAPSHOT_WAIT;
    let mut reason = "Noa から 3 秒以内に応答がありません".to_owned();
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match channel.snapshots.recv_timeout(left) {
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

fn main() -> Result<(), String> {
    if appearance::run_if_requested()? {
        return Ok(());
    }
    let mut snapshot_path = None;
    let mut grouping = None;
    let mut tab = None;
    let mut initial_filter = None;
    let mut prefs_path = None;
    let mut demo = false;
    let mut demo_closed = false;
    let mut size = DEFAULT_SIZE;
    let mut script = keys::Script::default();
    for arg in std::env::args().skip(1) {
        if let Some(path) = arg.strip_prefix("--snapshot=") {
            snapshot_path = Some(PathBuf::from(path));
        } else if let Some(name) = arg.strip_prefix("--group=") {
            grouping = Some(
                Grouping::parse(name).ok_or_else(|| format!("unknown group {name:?}\n{USAGE}"))?,
            );
        } else if let Some(name) = arg.strip_prefix("--tab=") {
            tab = Some(Tab::parse(name).ok_or_else(|| format!("unknown tab {name:?}\n{USAGE}"))?);
        } else if let Some(query) = arg.strip_prefix("--filter=") {
            initial_filter = Some(query.to_owned());
        } else if let Some(path) = arg.strip_prefix("--prefs=") {
            prefs_path = Some(PathBuf::from(path));
        } else if let Some(arg) = arg.strip_prefix("--size=") {
            size = parse_size(arg)?;
        } else if script.arg(&arg).map_err(|e| format!("{e}\n{USAGE}"))? {
        } else if arg == "--demo" {
            demo = true;
        } else if arg == "--demo-closed" {
            demo = true;
            demo_closed = true;
        } else {
            return Err(format!("unknown option {arg:?}\n{USAGE}"));
        }
    }
    script.needs_snapshot(keys::Shot {
        snapshot: snapshot_path.is_some(),
        demo,
    })?;
    // A snapshot leaves the person's saved view alone unless given a file.
    let prefs_path = match prefs_path {
        Some(path) => Some(path),
        None if snapshot_path.is_some() => None,
        None => dashboard::default_prefs_path(),
    };
    let mut store = prefs_path.map(PrefsStore::at);
    let prefs = store
        .as_mut()
        .map(PrefsStore::load)
        .unwrap_or_default()
        .overridden(tab, grouping, initial_filter);
    let canned = move || {
        if demo_closed {
            fleet::canned_with_closed()
        } else {
            fleet::canned()
        }
    };
    let persisting = |screen: Dashboard, store: Option<PrefsStore>| match store {
        Some(store) => screen.persisting(store),
        None => screen,
    };
    if let Some(path) = snapshot_path {
        let screen = if demo {
            Dashboard::with_prefs(&prefs, canned())
        } else {
            Dashboard::of_snapshot_with_prefs(&prefs, first_live_snapshot()?)
        };
        let mut screen = persisting(screen, store);
        snapshot(&path, &mut screen, size, script)?;
        println!("wrote {}", path.display());
        return Ok(());
    }
    App::new(options(), move |setup| {
        let report_waker = setup.waker.clone();
        if demo {
            return Box::new(persisting(
                Dashboard::with_prefs(&prefs, canned()).with_waker(move || report_waker.wake()),
                store,
            ));
        }
        let waker = setup.waker.clone();
        let channel = live::start(move || waker.wake());
        Box::new(persisting(
            Dashboard::live_with_prefs(&prefs, channel).with_waker(move || report_waker.wake()),
            store,
        ))
    })
    .run()
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_settles_when_nothing_changes() {
        struct State {
            name: &'static str,
            closed: bool,
            tab: Option<&'static str>,
            filter: Option<&'static str>,
            keys: &'static str,
        }
        let state = |name, closed, tab, filter, keys| State {
            name,
            closed,
            tab,
            filter,
            keys,
        };
        let states = [
            state("main", false, None, None, ""),
            state("closed", true, None, None, ""),
            state("drawer", false, None, None, "j "),
            state("drawer-input", false, None, None, "jjj "),
            state("stats", false, Some("stats"), None, ""),
            state("map", false, Some("map"), None, ""),
            state("timeline", false, Some("timeline"), None, ""),
            state("nomatch", false, None, Some("zzzz"), ""),
            state("outside", false, None, Some("agy"), ""),
            state("help", false, None, None, "?"),
            state("attention", false, None, None, "2"),
            state("ended", true, None, None, "3"),
            state("ended-drawer", true, None, None, "3j "),
        ];
        let sizes = [Size::new(1280.0, 800.0), Size::new(720.0, 640.0)];
        for State {
            name,
            closed,
            tab,
            filter,
            keys,
        } in states
        {
            for size in sizes {
                let prefs = dashboard::Prefs::default().overridden(
                    tab.map(|name| Tab::parse(name).unwrap()),
                    None,
                    filter.map(str::to_owned),
                );
                let fleet = if closed {
                    fleet::canned_with_closed()
                } else {
                    fleet::canned()
                };
                let mut screen = Dashboard::with_prefs(&prefs, fleet);
                let mut text = TextStore::new(Default::default());
                screen.prepare(size, &mut text);
                for key in keys::parse_keys(keys).unwrap() {
                    screen.dispatch(key, &mut text);
                    screen.prepare(size, &mut text);
                }
                let mut changed = 0;
                while screen.prepare(size, &mut text) {
                    changed += 1;
                    assert!(changed < 5, "{name} {size:?} never settles");
                }
                assert!(!screen.tree().wants_animation_frame(), "{name} {size:?}");
                assert!(!screen.prepare(size, &mut text), "{name} {size:?}");
            }
        }
    }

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
        let ja = "Noa · エージェント運用ダッシュボード";
        let en = "Noa · Agent Operations Dashboard";
        assert_eq!(title(env(&[("LANG", "ja_JP.UTF-8")]), || None), ja);
        assert_eq!(title(env(&[("LANG", "en_US.UTF-8")]), || None), en);
        // LC_ALL wins over LANG; an empty one is skipped.
        assert_eq!(
            title(
                env(&[("LC_ALL", "en_US.UTF-8"), ("LANG", "ja_JP.UTF-8")]),
                || None
            ),
            en
        );
        assert_eq!(
            title(env(&[("LC_ALL", ""), ("LANG", "ja_JP.UTF-8")]), || None),
            ja
        );
        // No locale variables: the system's preferred language.
        assert_eq!(title(env(&[]), || Some("ja-JP".into())), ja);
        assert_eq!(title(env(&[]), || Some("en-US".into())), en);
        assert_eq!(title(env(&[]), || None), en);
    }

    #[test]
    fn size_parses() {
        assert_eq!(parse_size("1100x700"), Ok((1100, 700)));
        assert_eq!(parse_size("1920x1200"), Ok((1920, 1200)));
        assert_eq!(parse_size("3840x2160"), Ok((3840, 2160)));
        assert_eq!(parse_size("4096x2048"), Ok((4096, 2048)));
        assert_eq!(parse_size("4096x1"), Ok((4096, 1)));
        let err = parse_size("1100").unwrap_err();
        assert!(err.contains(USAGE), "{err}");
    }

    #[test]
    fn sizes_beyond_the_render_target_are_rejected() {
        for arg in [
            "8193x700",
            "700x8193",
            "4097x1",
            "1x4097",
            "8192x8192",
            "4096x4096",
            "32768x32768",
            "4294967295x4294967295",
            "0x700",
            "1100x0",
            "axb",
        ] {
            let err = parse_size(arg).unwrap_err();
            assert!(err.contains(USAGE), "{arg}: {err}");
        }
    }

    #[test]
    fn the_readback_counts_its_padded_rows() {
        // 4065 px is 8130 at 2x, 32520 bytes a row, padded to 32768: 4120
        // rows fit the budget unpadded (133982400 bytes) but not padded
        // (135004160).
        let err = parse_size("4065x2060").unwrap_err();
        assert!(err.contains("too large"), "{err}");
        assert_eq!(
            render_size((4065, 2048)).unwrap(),
            ((8130, 4096), READBACK_BUDGET)
        );
    }

    #[test]
    fn what_a_snapshot_allocates_stays_inside_the_renderer() {
        // The largest sizes accepted, each way: the GPU readback stays
        // under the device's buffer limit with half of it to spare, the
        // render target inside WebGPU's guaranteed texture size, and the
        // CPU renderer's frame (16 bytes a pixel) at most 512 MiB.
        for size in [(4096, 2048), (2048, 4096), (3840, 2160), (4096, 1)] {
            let ((width, height), bytes) = render_size(size).unwrap();
            assert!(width <= MAX_SIDE_PX && height <= MAX_SIDE_PX, "{size:?}");
            assert!(bytes <= DEVICE_BUFFER_MAX / 2, "{size:?}: {bytes}");
            assert!(width * height * 16 <= 512 << 20, "{size:?}");
        }
    }
}
