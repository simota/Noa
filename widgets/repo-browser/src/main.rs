#[path = "../../shared/appearance.rs"]
mod appearance;
#[path = "../../shared/keys.rs"]
mod keys;
#[path = "../../shared/chrome"]
mod chrome {
    pub mod controls;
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

mod git;
mod live;
mod model;
mod ui;

/// Heap use of test builds, for the benchmarks' allocation figures. The
/// counts are process-wide: read them with the benchmark running alone.
#[cfg(test)]
pub(crate) mod heap {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    struct Counting;

    static LIVE: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);
    static ALLOCS: AtomicUsize = AtomicUsize::new(0);

    fn grew(by: usize) {
        let live = LIVE.fetch_add(by, Relaxed) + by;
        PEAK.fetch_max(live, Relaxed);
    }

    // SAFETY: every call is passed on to `System` unchanged.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc(layout) };
            if !ptr.is_null() {
                ALLOCS.fetch_add(1, Relaxed);
                grew(layout.size());
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) };
            LIVE.fetch_sub(layout.size(), Relaxed);
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let new = unsafe { System.realloc(ptr, layout, new_size) };
            if !new.is_null() {
                ALLOCS.fetch_add(1, Relaxed);
                if new_size >= layout.size() {
                    grew(new_size - layout.size());
                } else {
                    LIVE.fetch_sub(layout.size() - new_size, Relaxed);
                }
            }
            new
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    /// `f()` with the allocations it made and its peak heap use above what
    /// was live when it started, in bytes.
    pub fn measure<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
        let start = LIVE.load(Relaxed);
        PEAK.store(start, Relaxed);
        let allocs = ALLOCS.load(Relaxed);
        let out = f();
        (
            out,
            ALLOCS.load(Relaxed) - allocs,
            PEAK.load(Relaxed).saturating_sub(start),
        )
    }
}

use std::path::PathBuf;

use std::time::Duration;

use noa_gpui_platform::{App, AppOptions, Headless, Screen};
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use crate::ui::{RepoBrowser, SnapshotView};

const USAGE: &str = "usage: repo-browser [--demo] [--worktree=PATH] [--base=REF] \
                     [--snapshot=FILE.png [--size=WxH] [--keys=SEQ] [--click=X,Y] [--merge | --commit] [--composer]]\n  \
                     live data from the running Noa control server by default; \
                     --demo shows canned multi-worktree data;\n  \
                     --worktree selects the worktree holding PATH, including local browsing without Noa;\n  \
                     --repo=PATH is the equivalent shared Noa helper launch argument;\n  \
                     --base sets the initial comparison ref for discovered repositories; --worktree selects the intended worktree;\n  \
                     comparison refs may name branches, remotes, tags or commits (not with --demo);\n  \
                     --merge shows a predicted merge conflict, --commit the newest commit, \
                     --composer quotes the selection into the review prompt\n  --keys=SEQ and --click=X,Y (logical px; --demo only) send input before the snapshot, in command-line order: typed characters, <Enter> <Esc> <Space> <Tab> <S-Tab> <Up> <Down> <Left> <Right> <Backspace>, chords like <Cmd-K> <Cmd-Enter> (any other < is typed)";
const DEFAULT_SIZE: (u32, u32) = (1440, 900);
const SNAPSHOT_SCALE: f32 = 2.0;
const FIRST_SNAPSHOT_WAIT: Duration = Duration::from_secs(3);
/// How long a live snapshot waits for the selected file's, commit's or
/// merge conflict's text after the listing.
const CONTENT_WAIT: Duration = Duration::from_secs(3);

/// The window title. Off macOS, winit draws the title bar itself on Wayland
/// (GNOME) with a single font and no glyph fallback, so a Japanese title shows
/// as boxes there: it stays English.
fn window_title() -> &'static str {
    if cfg!(target_os = "macos") {
        "Noa · Repo Browser（横断リポジトリ＆差分レビュー）"
    } else {
        "Noa · Repo Browser"
    }
}

fn options() -> AppOptions {
    AppOptions {
        title: window_title().into(),
        size: (1440.0, 900.0),
        min_size: Some(ui::MIN_WINDOW),
        ..AppOptions::new("Noa Repo Browser")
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

fn parse_base(arg: &str) -> Result<String, String> {
    if arg.trim().is_empty() || arg.starts_with('-') || arg.contains(char::is_control) {
        Err(format!(
            "--base needs a nonempty Git reference, not an option\n{USAGE}"
        ))
    } else {
        Ok(arg.to_owned())
    }
}

/// `--repo` follows the shared Noa helper launch contract; keep the existing
/// `--worktree` argument used by Agent Dashboard and command-line callers.
fn parse_worktree_arg(arg: &str) -> Option<Result<String, String>> {
    arg.strip_prefix("--worktree=")
        .or_else(|| arg.strip_prefix("--repo="))
        .map(|path| {
            if path.trim().is_empty() {
                Err(format!("--worktree / --repo needs a path\n{USAGE}"))
            } else {
                Ok(path.to_owned())
            }
        })
}

/// Renders `screen` with the text store it was prepared with, if any.
fn render_snapshot(
    path: &PathBuf,
    screen: &mut dyn Screen,
    size: (u32, u32),
    text: &mut TextStore,
    script: &keys::Script,
) -> Result<(), String> {
    let mut headless = Headless::new_or_software();
    let viewport = Size::new(size.0 as f32, size.1 as f32);
    script.run(screen, text, viewport);
    headless
        .render_screen(screen, text, size, SNAPSHOT_SCALE)
        .map_err(|e| e.to_string())?
        .save_png(path)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// The command line, checked.
#[derive(Debug, Default)]
struct Args {
    snapshot_path: Option<PathBuf>,
    demo: bool,
    composer: bool,
    view: Option<String>,
    worktree: Option<String>,
    base: Option<String>,
    size: (u32, u32),
    script: keys::Script,
    help: bool,
}

/// Reads the arguments after the program name. Scripted input (`--keys`,
/// `--click`) is refused unless the snapshot shows the demo: a live snapshot
/// holds the running Noa's channel, and a scripted click on "ペインを開く" or
/// "送信" would focus or type into a real pane.
fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        size: DEFAULT_SIZE,
        ..Args::default()
    };
    let mut scripted = false;
    for arg in args {
        if let Some(path) = arg.strip_prefix("--snapshot=") {
            parsed.snapshot_path = Some(PathBuf::from(path));
        } else if parsed
            .script
            .arg(&arg)
            .map_err(|e| format!("{e}\n{USAGE}"))?
        {
            scripted = true;
        } else if let Some(raw) = arg.strip_prefix("--size=") {
            parsed.size = parse_size(raw)?;
        } else if let Some(path) = parse_worktree_arg(&arg) {
            parsed.worktree = Some(path?);
        } else if let Some(reference) = arg.strip_prefix("--base=") {
            parsed.base = Some(parse_base(reference)?);
        } else if arg == "--composer" {
            parsed.composer = true;
        } else if arg == "--merge" || arg == "--commit" {
            if parsed.view.is_some() {
                return Err(format!("--merge and --commit exclude each other\n{USAGE}"));
            }
            parsed.view = Some(arg);
        } else if arg == "--demo" {
            parsed.demo = true;
        } else if arg == "--help" || arg == "-h" {
            parsed.help = true;
            return Ok(parsed);
        } else {
            return Err(format!("unknown option {arg:?}\n{USAGE}"));
        }
    }

    if parsed.demo && parsed.base.is_some() {
        return Err(format!(
            "--base cannot be used with --demo (demo comparisons use main)\n{USAGE}"
        ));
    }
    parsed
        .script
        .needs_snapshot(parsed.snapshot_path.is_some())
        .map_err(|e| format!("{e}\n{USAGE}"))?;
    if scripted && !parsed.demo {
        return Err(format!(
            "--keys and --click need --demo: a live snapshot is connected to the running Noa, \
             which scripted input must never reach\n{USAGE}"
        ));
    }
    Ok(parsed)
}

fn main() -> Result<(), String> {
    if appearance::run_if_requested()? {
        return Ok(());
    }
    let Args {
        snapshot_path,
        demo,
        composer,
        view,
        mut worktree,
        base,
        size,
        script,
        help,
    } = parse_args(std::env::args().skip(1))?;
    if help {
        println!("{USAGE}");
        return Ok(());
    }

    if let Some(path) = snapshot_path {
        let view = match view.as_deref() {
            Some("--merge") => SnapshotView::Merge,
            Some("--commit") => SnapshotView::Commit,
            _ => SnapshotView::Diff,
        };
        // One text store from the first layout to the render.
        let mut text = TextStore::new(Default::default());
        let mut screen = if demo {
            let mut screen = RepoBrowser::demo();
            if let Some(path) = worktree {
                screen.preselect_worktree(path, &mut text);
            }
            match view {
                SnapshotView::Diff => {}
                SnapshotView::Merge => screen.show_first_merge(&mut text),
                SnapshotView::Commit => screen.show_first_commit(&mut text),
            }
            screen
        } else {
            // The live feed stays connected until the selection's text is in.
            // No script reaches this screen (`parse_args` refuses one).
            RepoBrowser::live_snapshot(
                if base.is_some() {
                    live::start_with_base(worktree.clone(), base.clone(), || {})
                } else {
                    live::start(worktree.clone(), || {})
                },
                worktree,
                view,
                &mut text,
                Size::new(size.0 as f32, size.1 as f32),
                FIRST_SNAPSHOT_WAIT,
                CONTENT_WAIT,
            )?
        };
        if composer {
            screen.show_composer();
        }
        render_snapshot(&path, &mut screen, size, &mut text, &script)?;
        println!("wrote {}", path.display());
        return Ok(());
    }

    App::new(options(), move |setup| {
        let mut screen = if demo {
            RepoBrowser::demo()
        } else {
            let waker = setup.waker.clone();
            let channel = if base.is_some() {
                live::start_with_base(worktree.clone(), base.clone(), move || waker.wake())
            } else {
                live::start(worktree.clone(), move || waker.wake())
            };
            RepoBrowser::live(channel)
        };
        if let Some(path) = worktree.take() {
            // Before the first frame: any text store will do.
            screen.preselect_worktree(path, &mut TextStore::new(Default::default()));
        }
        Box::new(screen)
    })
    .run()
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_repo_and_existing_worktree_arguments_select_the_same_path() {
        for path in ["/repo", "/repo with spaces/日本語;literal", "relative/repo"] {
            for flag in ["--repo", "--worktree"] {
                assert_eq!(
                    parse_worktree_arg(&format!("{flag}={path}"))
                        .unwrap()
                        .unwrap(),
                    path
                );
            }
        }
        for flag in ["--repo", "--worktree"] {
            assert!(parse_worktree_arg(&format!("{flag}=")).unwrap().is_err());
            assert!(parse_worktree_arg(&format!("{flag}=  ")).unwrap().is_err());
        }
        assert!(parse_worktree_arg("--base=develop").is_none());
        assert!(parse_worktree_arg("--repository=/repo").is_none());
    }

    fn args(list: &[&str]) -> Result<Args, String> {
        parse_args(list.iter().map(|a| (*a).to_owned()))
    }

    #[test]
    fn scripted_input_is_refused_unless_the_snapshot_shows_the_demo() {
        for script in ["--keys=<Tab><Space>", "--click=120,48"] {
            for live in [
                vec!["--snapshot=/tmp/x.png", script],
                vec![script, "--snapshot=/tmp/x.png", "--worktree=/repo"],
                vec!["--snapshot=/tmp/x.png", "--commit", script, "--base=main"],
            ] {
                let error = args(&live).unwrap_err();
                assert!(error.contains("need --demo"), "{live:?}: {error}");
            }
            assert!(args(&[script]).is_err(), "without --snapshot");
            let demo = args(&["--demo", "--snapshot=/tmp/x.png", script]).unwrap();
            assert!(demo.demo && demo.snapshot_path.is_some());
            assert_ne!(demo.script, keys::Script::default());
        }
        let live = args(&["--snapshot=/tmp/x.png", "--worktree=/repo"]).unwrap();
        assert!(!live.demo);
        assert_eq!(live.script, keys::Script::default(), "nothing scripted");
    }

    #[test]
    fn comparison_arguments_accept_refs_and_reject_missing_or_option_like_values() {
        for reference in [
            "develop",
            "refs/remotes/origin/release",
            "refs/tags/v1",
            "develop~2",
        ] {
            assert_eq!(parse_base(reference).unwrap(), reference);
        }
        for reference in ["", "  ", "--output=/tmp/file", "main\n", "main\0other"] {
            assert!(parse_base(reference).is_err());
        }
    }
}
