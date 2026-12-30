//! Measures the live screen of an Android emulator as the Mobile Preview window gets it:
//! from an order to `Viewer` until the picture is there for the window to take.
//!
//!     cargo run --release --example mobile_live                 every scenario
//!     cargo run --release --example mobile_live -- tap 60 20    one scenario, with the
//!                                       milliseconds of `screencap` and of `input`
//!     cargo run --release --example mobile_live -- tap 60 20 one-at-a-time
//!                                       on a device that never does two things at once
//!     cargo run --release --example mobile_live -- attached 200,400 [times slower]
//!                                       taps and drags on the only running emulator
//!
//! All but the last use a real adb and a stand-in for the emulator (`device.rs`), which
//! has no graphics: how long its programs take is a setting and not a measurement.

mod device;

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use web_preview::mobile::live::{Input, Viewer, ViewerNews};
use web_preview::mobile::{Device, Power, Touch, adb};

const SERVER_PORT: &str = "ANDROID_ADB_SERVER_PORT";
const SCENARIOS: [&str; 5] = ["still", "blink", "moving", "tap", "drag"];
const COSTS: [(u64, u64); 3] = [(30, 20), (80, 30), (200, 50)];
const TAPS: usize = 25;
const DRAGS: usize = 5;
const MOVES: u32 = 60;
const FRAME: Duration = Duration::from_millis(16);
/// Long enough for the last touch to have arrived and to be shown.
const REST: Duration = Duration::from_secs(3);
const LIMIT: Duration = Duration::from_secs(20);

struct Bench {
    home: PathBuf,
    child: Child,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = self.adb().arg("kill-server").status();
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

impl Bench {
    fn start() -> Bench {
        let home = std::env::temp_dir().join(format!("noa-bench-{}", std::process::id()));
        let sdk = home.join("sdk");
        for part in ["platform-tools", "emulator"] {
            fs::create_dir_all(sdk.join(part)).unwrap();
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let adb = std::env::split_paths(&path).map(|at| at.join("adb"));
        let adb = adb
            .into_iter()
            .find(|adb| adb.is_file())
            .expect("adb in PATH");
        std::os::unix::fs::symlink(adb, sdk.join("platform-tools/adb")).unwrap();
        std::os::unix::fs::symlink("/bin/true", sdk.join("emulator/emulator")).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["device".as_ref(), home.as_os_str()])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n", "ports 5554 and 5555 must be free");
        // A port of its own, so that no server of an earlier run answers.
        let free = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let server_port = free.local_addr().unwrap().port();
        drop(free);
        // SAFETY: no other thread runs yet.
        unsafe {
            std::env::set_var("ANDROID_HOME", &sdk);
            std::env::set_var(SERVER_PORT, server_port.to_string());
        }
        let bench = Bench { home, child };
        assert!(bench.adb().arg("start-server").status().unwrap().success());
        bench
    }

    fn adb(&self) -> Command {
        let mut adb = Command::new(self.home.join("sdk/platform-tools/adb"));
        adb.stderr(Stdio::null());
        adb
    }

    fn set(&self, name: &str, value: u64) {
        fs::write(self.home.join(name), value.to_string()).unwrap();
    }

    fn noted(&self, name: &str) -> Vec<(u128, String)> {
        let text = fs::read_to_string(self.home.join(name)).unwrap_or_default();
        let lines = text
            .lines()
            .map(|line| line.split_once(' ').unwrap_or((line, "")));
        lines
            .map(|(at, what)| (at.parse().unwrap(), what.to_owned()))
            .collect()
    }
}

fn running() -> Device {
    let started = Instant::now();
    loop {
        let found = adb::devices().unwrap().devices;
        if let Some(on) = found.into_iter().find(|device| device.power == Power::On) {
            return on;
        }
        assert!(started.elapsed() < LIMIT, "no emulator is running");
        thread::sleep(Duration::from_millis(100));
    }
}

struct Seen {
    at: u128,
    inputs: u64,
    tick: u64,
}

struct Window {
    viewer: Viewer,
    woken: std::sync::mpsc::Receiver<()>,
    seen: Vec<Seen>,
}

impl Window {
    fn open(device: Device) -> Window {
        let (wake, woken) = std::sync::mpsc::channel();
        let viewer = Viewer::start(
            device,
            Arc::new(move || {
                let _ = wake.send(());
            }),
        );
        let mut window = Window {
            viewer,
            woken,
            seen: Vec::new(),
        };
        assert!(
            window.watch_until(LIMIT, |window| !window.seen.is_empty()),
            "no picture came"
        );
        window
    }

    fn watch_until(&mut self, limit: Duration, is_done: impl Fn(&Window) -> bool) -> bool {
        let deadline = Instant::now() + limit;
        while !is_done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            if self.woken.recv_timeout(left).is_err() {
                return false;
            }
            for news in self.viewer.poll() {
                assert!(matches!(news, ViewerNews::Connected { .. }), "{news:?}");
            }
            if let Some(shot) = self.viewer.take_picture() {
                let at = device::now();
                let stamp = shot.image.pixels.get(device::STAMP..device::STAMP + 16);
                let word = |at: usize| {
                    let bytes = stamp.and_then(|stamp| stamp.get(at * 8..at * 8 + 8));
                    bytes.map_or(0, |bytes| u64::from_le_bytes(bytes.try_into().unwrap()))
                };
                self.seen.push(Seen {
                    at,
                    inputs: word(0),
                    tick: word(1),
                });
            }
        }
        true
    }

    fn watch_for(&mut self, time: Duration) {
        self.watch_until(time, |_| false);
    }

    fn touch(&self, touch: Touch, at: (f64, f64)) {
        self.viewer.input(Input::Touch(touch, at));
    }
}

/// CPU seconds of this program with the adb clients it waited for, and of the adb server.
fn cpu_used() -> (f64, f64) {
    let of = |who| {
        let used = used_by(who);
        let seconds = |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
        seconds(used.ru_utime) + seconds(used.ru_stime)
    };
    (
        of(libc::RUSAGE_SELF) + of(libc::RUSAGE_CHILDREN) + alive("adb"),
        alive("server"),
    )
}

/// The most memory this program held so far.
fn most_memory() -> f64 {
    let unit = if cfg!(target_os = "macos") {
        1.0
    } else {
        1024.0
    };
    used_by(libc::RUSAGE_SELF).ru_maxrss as f64 * unit / 1e6
}

fn used_by(who: libc::c_int) -> libc::rusage {
    // SAFETY: getrusage fills in the plain structure it is given.
    unsafe {
        let mut used: libc::rusage = std::mem::zeroed();
        libc::getrusage(who, &mut used);
        used
    }
}

/// The clients that still run are not in RUSAGE_CHILDREN. Linux only; 0 elsewhere.
fn alive(which: &str) -> f64 {
    let mine = std::process::id().to_string();
    let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
    let port = std::env::var(SERVER_PORT).unwrap_or_default();
    let mut seconds = 0.0;
    for process in processes {
        let Ok(stat) = fs::read_to_string(process.path().join("stat")) else {
            continue;
        };
        let Some((head, rest)) = stat.rsplit_once(") ") else {
            continue;
        };
        let words: Vec<&str> = rest.split(' ').collect();
        let line = fs::read_to_string(process.path().join("cmdline")).unwrap_or_default();
        let is_wanted = match which {
            "server" => line.contains("fork-server") && line.contains(&port),
            _ => head.ends_with("(adb") && words[1] == mine,
        };
        if is_wanted {
            let ticks: f64 = words[11].parse::<f64>().unwrap() + words[12].parse::<f64>().unwrap();
            seconds += ticks / 100.0;
        }
    }
    seconds
}

fn spread(mut values: Vec<f64>) -> String {
    if values.is_empty() {
        return "none".into();
    }
    values.sort_by(f64::total_cmp);
    let at = |part: f64| values[((values.len() - 1) as f64 * part).round() as usize];
    format!(
        "p50 {:.0}  p90 {:.0}  max {:.0} ms (n={})",
        at(0.5),
        at(0.9),
        at(1.0),
        values.len()
    )
}

fn ms(from: u128, to: u128) -> f64 {
    to.saturating_sub(from) as f64 / 1e6
}

fn run(bench: &Bench, scenario: &str, (screencap, input): (u64, u64)) {
    let _ = fs::remove_file(bench.home.join("inputs"));
    bench.set("screencap_ms", screencap);
    bench.set("input_ms", input);
    bench.set(
        "tick_ms",
        match scenario {
            "moving" => 16,
            "blink" => 500,
            _ => 0,
        },
    );
    let mut window = Window::open(running());
    window.watch_for(Duration::from_millis(800));
    window.seen.clear();
    let _ = fs::remove_file(bench.home.join("captures"));
    let (began, used) = (Instant::now(), cpu_used());
    let mut told = Vec::new();
    match scenario {
        "still" | "blink" | "moving" => window.watch_for(Duration::from_secs(8)),
        "tap" => {
            let mut waits = Vec::new();
            for tap in 0..TAPS {
                window.watch_for(Duration::from_millis(550 + (tap as u64 * 37) % 200));
                let shown = bench.noted("inputs").len() as u64;
                window.touch(Touch::Down, (100.0, 100.0));
                window.watch_for(Duration::from_millis(60));
                let lifted = device::now();
                window.touch(Touch::Up, (100.0, 100.0));
                let has_both =
                    |window: &Window| window.seen.last().is_some_and(|s| s.inputs >= shown + 2);
                assert!(window.watch_until(LIMIT, has_both));
                waits.push(ms(lifted, window.seen.last().unwrap().at));
            }
            told.push(format!("lift to picture {}", spread(waits)));
        }
        "drag" => {
            let (mut firsts, mut lags, mut pictures, mut moved) = (Vec::new(), Vec::new(), 0, 0);
            for _ in 0..DRAGS {
                window.watch_for(Duration::from_millis(700));
                let before = bench.noted("inputs").len();
                window.seen.clear();
                let down = device::now();
                window.touch(Touch::Down, (100.0, 100.0));
                for step in 1..=MOVES {
                    window.watch_for(FRAME);
                    window.touch(Touch::Move, (100.0, 100.0 + f64::from(step) * 8.0));
                }
                let lifted = device::now();
                pictures += window
                    .seen
                    .iter()
                    .filter(|s| s.inputs > before as u64)
                    .count();
                window.touch(Touch::Up, (100.0, 580.0));
                let is_lifted = |_: &Window| {
                    bench
                        .noted("inputs")
                        .last()
                        .is_some_and(|(_, what)| what.contains("UP"))
                };
                while !is_lifted(&window) {
                    window.watch_for(Duration::from_millis(5));
                }
                window.watch_for(Duration::from_millis(400));
                let first = window.seen.iter().find(|s| s.inputs > before as u64);
                firsts.push(ms(down, first.map_or(u128::MAX, |s| s.at)));
                for (at, what) in &bench.noted("inputs")[before..] {
                    match what.contains("UP") {
                        true => lags.push(ms(lifted, *at)),
                        false if what.contains("MOVE") => moved += 1,
                        false => {}
                    }
                }
            }
            told.push(format!("press to picture {}", spread(firsts)));
            told.push(format!("lift to device {}", spread(lags)));
            told.push(format!(
                "per drag of {:.2} s: {:.1} pictures of it, {:.1} moves on the device",
                (FRAME * MOVES).as_secs_f64(),
                pictures as f64 / DRAGS as f64,
                moved as f64 / DRAGS as f64
            ));
        }
        _ => panic!("scenarios: {SCENARIOS:?}, attached"),
    }
    let took = began.elapsed().as_secs_f64();
    let after = cpu_used();
    let captures = bench.noted("captures").len() as f64 / took;
    if scenario == "moving" {
        let ages = window
            .seen
            .iter()
            .map(|s| ms(u128::from(s.tick) * 1_000_000, s.at));
        told.push(format!(
            "{:.1} pictures/s, age {}",
            window.seen.len() as f64 / took,
            spread(ages.collect())
        ));
    }
    told.push(format!(
        "{captures:.1} captures/s, CPU {:.0}% window and adb, {:.0}% adb server, at most {:.0} MB",
        (after.0 - used.0) / took * 100.0,
        (after.1 - used.1) / took * 100.0,
        most_memory()
    ));
    println!(
        "{scenario:7} screencap {screencap:3} ms, input {input:2} ms: {}",
        told.join("; ")
    );
}

/// Taps and drags at the place, on an emulator that shows something still which both
/// change. This shows every touch on any screen:
///
///     adb shell settings put system pointer_location 1
///     adb shell settings put secure icon_blacklist clock
///
/// An emulator without hardware acceleration needs `slower` gestures, 25 times or so.
fn attached(at: (f64, f64), slower: u32) {
    let taps = (TAPS / slower as usize).max(4);
    let drags = (DRAGS / slower as usize).max(2);
    let (frame, rest) = (FRAME * slower, REST * slower.div_ceil(5));
    let mut window = Window::open(running());
    let (mut lifts, mut presses, mut pictures) = (Vec::new(), Vec::new(), 0);
    // The same touch again would look the same, and nothing would seem to change.
    let mut places = (0..).map(|nth| (at.0 + f64::from(nth) * 5.0, at.1));
    for at in places.by_ref().take(taps) {
        window.watch_for(rest);
        let shown = window.seen.len();
        window.touch(Touch::Down, at);
        window.watch_for(Duration::from_millis(60) * slower);
        let lifted = device::now();
        window.touch(Touch::Up, at);
        window.watch_for(rest);
        if window.seen.len() > shown {
            lifts.push(ms(lifted, window.seen.last().unwrap().at));
        }
    }
    for at in places.take(drags) {
        window.watch_for(rest);
        let shown = window.seen.len();
        let pressed = device::now();
        window.touch(Touch::Down, at);
        for step in 1..=MOVES {
            window.watch_for(frame);
            window.touch(Touch::Move, (at.0, at.1 + f64::from(step) * 3.0));
        }
        pictures += window.seen.len() - shown;
        window.touch(Touch::Up, (at.0, at.1 + f64::from(MOVES) * 3.0));
        if window.watch_until(LIMIT * 3, |window| window.seen.len() > shown) {
            presses.push(ms(pressed, window.seen[shown].at));
        }
    }
    println!("tap: lift to last changed picture {}", spread(lifts));
    println!("drag: press to first changed picture {}", spread(presses));
    println!(
        "{:.1} pictures per drag of {:.2} s",
        pictures as f64 / drags as f64,
        (frame * MOVES).as_secs_f64()
    );
}

fn main() {
    let mut words: Vec<String> = std::env::args().collect();
    let name = Path::new(&words.remove(0))
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    if device::run_as_a_program(&name, &words) {
        return;
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words[..] {
        ["device", home] => device::serve(Path::new(home)).unwrap(),
        ["attached", at, ref slower @ ..] => {
            let (x, y) = at.split_once(',').expect("X,Y in points");
            let slower = slower.first().map_or(1, |times| times.parse().unwrap());
            attached((x.parse().unwrap(), y.parse().unwrap()), slower);
        }
        [scenario, screencap, input, ref rest @ ..] => {
            let costs = (screencap.parse().unwrap(), input.parse().unwrap());
            let bench = Bench::start();
            bench.set("one_at_a_time", u64::from(rest == ["one-at-a-time"]));
            run(&bench, scenario, costs);
        }
        [] => {
            let bench = Bench::start();
            for costs in COSTS {
                for scenario in SCENARIOS {
                    run(&bench, scenario, costs);
                }
            }
        }
        _ => panic!("see the top of the source"),
    }
}
