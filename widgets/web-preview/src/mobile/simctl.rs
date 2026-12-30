use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::program::{output, output_given};
use super::{App, Device, Handle, LogEntry, LogQuery, Phone, Platform, Power, unavailable};
use crate::error::Result;
use crate::model::Level;

const QUICK: Duration = Duration::from_secs(30);
const SLOW: Duration = Duration::from_secs(180);
const LOOK_INTERVAL: Duration = Duration::from_millis(250);
const MAX_PRINTED: u64 = 64 * 1024;
const IOS: &str = "iOS ";
const RUNTIME_PREFIX: &str = "com.apple.CoreSimulator.SimRuntime.";

fn simctl(words: &[&str]) -> Command {
    let mut command = Command::new("/usr/bin/xcrun");
    command.arg("simctl").args(words);
    command
}

#[derive(Deserialize)]
struct Listing {
    devices: BTreeMap<String, Vec<Listed>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    udid: String,
    name: String,
    state: String,
    data_path: PathBuf,
}

pub fn is_installed() -> bool {
    let mut find = Command::new("/usr/bin/xcrun");
    let found = output(find.args(["--find", "simctl"]), QUICK);
    !found.is_err_and(|error| error.code == crate::error::ErrorCode::Unavailable)
}

pub fn devices() -> Result<Vec<Device>> {
    if !cfg!(target_os = "macos") {
        return Err(unavailable("iOS シミュレーターは macOS だけで使えます"));
    }
    let listed = output(&mut simctl(&["list", "devices", "available", "-j"]), QUICK)?;
    devices_in(&listed)
}

fn devices_in(listing: &[u8]) -> Result<Vec<Device>> {
    let start = listing.iter().position(|byte| *byte == b'{').unwrap_or(0);
    let listing: Listing = serde_json::from_slice(&listing[start..])
        .map_err(|error| unavailable(format!("simctl の一覧を読めません: {error}")))?;
    let systems = listing.devices.into_iter();
    let systems = systems.map(|(runtime, listed)| (os_name(&runtime), listed));
    let of_ios = systems.filter(|(os, _)| os.starts_with(IOS));
    let devices = of_ios.flat_map(|(os, listed)| {
        listed.into_iter().map(move |device| Device {
            id: device.udid,
            name: device.name,
            os: os.clone(),
            platform: Platform::Ios,
            power: match device.state.as_str() {
                "Booted" => Power::On,
                "Shutdown" => Power::Off,
                "Shutting Down" => Power::Ending,
                _ => Power::Starting,
            },
            handle: Handle::Simulator {
                data: device.data_path,
            },
        })
    });
    Ok(devices.collect())
}

/// `com.apple.CoreSimulator.SimRuntime.iOS-26-5` is iOS 26.5.
fn os_name(runtime: &str) -> String {
    let short = runtime.strip_prefix(RUNTIME_PREFIX).unwrap_or(runtime);
    match short.split_once('-') {
        Some((system, version)) => format!("{system} {}", version.replace('-', ".")),
        None => short.into(),
    }
}

pub fn boot(device: &Device) -> Result<()> {
    if device.power == Power::Ending {
        wait_until_off(device)?;
    }
    if matches!(device.power, Power::Off | Power::Ending) {
        output(&mut simctl(&["boot", &device.id]), QUICK)?;
    }
    output(&mut simctl(&["bootstatus", &device.id]), SLOW).map(drop)
}

fn wait_until_off(device: &Device) -> Result<()> {
    let deadline = Instant::now() + SLOW;
    while Instant::now() < deadline {
        let mut found = devices()?.into_iter();
        if found.any(|found| found.id == device.id && found.power == Power::Off) {
            return Ok(());
        }
        thread::sleep(LOOK_INTERVAL);
    }
    Err(crate::error::Error::new(
        crate::error::ErrorCode::Timeout,
        format!(
            "{} が {} 秒以内に終了しませんでした",
            device.name,
            SLOW.as_secs()
        ),
    ))
}

pub fn shut_down(device: &Device) -> Result<()> {
    output(&mut simctl(&["shutdown", &device.id]), QUICK).map(drop)
}

#[cfg(all(target_os = "macos", feature = "native"))]
pub fn connect(device: &Device) -> Result<Box<dyn Phone>> {
    let developer = output(Command::new("/usr/bin/xcode-select").arg("-p"), QUICK)?;
    let developer = String::from_utf8_lossy(&developer).trim_end().to_owned();
    let phone = super::bridge::Simulator::open(Path::new(&developer), &device.id)?;
    Ok(Box::new(phone))
}

#[cfg(not(all(target_os = "macos", feature = "native")))]
pub fn connect(_device: &Device) -> Result<Box<dyn Phone>> {
    Err(unavailable("iOS シミュレーターは macOS だけで使えます"))
}

pub fn install(device: &Device, package: &Path) -> Result<()> {
    let mut command = simctl(&["install", &device.id]);
    output(command.arg(package), SLOW).map(drop)
}

#[derive(Deserialize)]
struct Installed {
    #[serde(rename = "ApplicationType")]
    kind: String,
    #[serde(rename = "CFBundleDisplayName")]
    shown: Option<String>,
    #[serde(rename = "CFBundleName")]
    name: Option<String>,
    #[serde(rename = "CFBundleExecutable")]
    executable: Option<String>,
    #[serde(rename = "Path")]
    path: Option<String>,
}

fn installed(device: &Device) -> Result<BTreeMap<String, Installed>> {
    let plist = output(&mut simctl(&["listapps", &device.id]), QUICK)?;
    let mut plutil = Command::new("/usr/bin/plutil");
    plutil.args(["-convert", "json", "-o", "-", "-"]);
    let json = output_given(&mut plutil, &plist, QUICK)?;
    serde_json::from_slice(&json)
        .map_err(|error| unavailable(format!("アプリの一覧を読めません: {error}")))
}

pub fn apps(device: &Device) -> Result<Vec<App>> {
    let apps = installed(device)?.into_iter();
    let users = apps.filter(|(_, app)| app.kind == "User");
    Ok(users
        .map(|(id, app)| App {
            name: app.shown.or(app.name).unwrap_or_default(),
            id,
        })
        .collect())
}

const STREAMS: [&str; 2] = ["out", "err"];

fn printed_name(app: &str, stream: &str) -> String {
    format!("noa-mobile-preview-{app}.{stream}")
}

pub fn launch(device: &Device, app: &str) -> Result<()> {
    let [out, err] = STREAMS.map(|stream| format!("/tmp/{}", printed_name(app, stream)));
    let (out, err) = (format!("--stdout={out}"), format!("--stderr={err}"));
    if let Handle::Simulator { data } = &device.handle {
        for stream in STREAMS {
            match std::fs::remove_file(data.join("tmp").join(printed_name(app, stream))) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(unavailable(format!("前の出力を消せません: {error}")));
                }
                _ => {}
            }
        }
    }
    let words = [
        "launch",
        "--terminate-running-process",
        &out,
        &err,
        &device.id,
        app,
    ];
    output(&mut simctl(&words), QUICK).map(drop)
}

pub fn printed(data: &Path, app: &str) -> Result<Option<String>> {
    let mut printed = None;
    for stream in STREAMS {
        let path = data.join("tmp").join(printed_name(app, stream));
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(unavailable(format!("アプリの出力を読めません: {error}"))),
        };
        let mut end = Vec::new();
        file.metadata()
            .map(|file| file.len().saturating_sub(MAX_PRINTED))
            .and_then(|start| file.seek(SeekFrom::Start(start)))
            .and_then(|_| file.take(MAX_PRINTED).read_to_end(&mut end))
            .map_err(|error| unavailable(format!("アプリの出力を読めません: {error}")))?;
        printed
            .get_or_insert_with(String::new)
            .push_str(&String::from_utf8_lossy(&end));
    }
    Ok(printed)
}

pub fn terminate(device: &Device, app: &str) -> Result<()> {
    output(&mut simctl(&["terminate", &device.id, app]), QUICK).map(drop)
}

pub fn open_url(device: &Device, url: &str) -> Result<()> {
    output(&mut simctl(&["openurl", &device.id, url]), QUICK).map(drop)
}

pub fn put_on_the_pasteboard(id: &str, text: &str) -> Result<()> {
    let mut command = simctl(&["pbcopy", id]);
    command.env("LC_ALL", "en_US.UTF-8");
    output_given(&mut command, text.as_bytes(), QUICK).map(drop)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Logged {
    timestamp: String,
    #[serde(default)]
    message_type: Option<String>,
    #[serde(default)]
    event_message: Option<String>,
    #[serde(default)]
    process_image_path: Option<String>,
    #[serde(default, rename = "processID")]
    process: u64,
    #[serde(default, rename = "processImageUUID")]
    build: Option<String>,
}

pub fn logs(device: &Device, query: &LogQuery) -> Result<Vec<LogEntry>> {
    let last = format!("{}s", query.last.as_secs());
    let mut words = vec![
        "spawn", &device.id, "log", "show", "--style", "ndjson", "--last", &last,
    ];
    if query.min_level < Level::Error {
        words.push("--info");
    }
    if query.min_level == Level::Debug {
        words.push("--debug");
    }
    let (predicate, strangers) = match &query.app {
        None => (None, Vec::new()),
        Some(app) => {
            let mut apps = installed(device)?;
            let wanted = apps.remove(app);
            let strangers = builds_of_namesakes(wanted.as_ref(), &apps)?;
            let own = only_from(app, wanted)?;
            let told = format!("process == \"{KEEPER}\" AND eventMessage CONTAINS \"app<\"");
            (Some(format!("({own}) OR ({told})")), strangers)
        }
    };
    if let Some(predicate) = &predicate {
        words.extend(["--predicate", predicate]);
    }
    let shown = output(&mut simctl(&words), SLOW)?;
    let strangers = Strangers {
        processes: match &query.app {
            Some(app) => processes_of_others(&shown, app),
            None => BTreeSet::new(),
        },
        builds: strangers,
    };
    Ok(entries_in(&shown, query.min_level, &strangers))
}

fn builds_of_namesakes(
    wanted: Option<&Installed>,
    others: &BTreeMap<String, Installed>,
) -> Result<Vec<String>> {
    let Some(wanted) = wanted else {
        return Ok(Vec::new());
    };
    let mut strangers = Vec::new();
    for other in others.values() {
        if other.executable == wanted.executable {
            strangers.extend(builds_at(other)?);
        }
    }
    if !strangers.is_empty() {
        let ours = builds_at(wanted)?;
        strangers.retain(|build| !ours.contains(build));
    }
    Ok(strangers)
}

fn builds_at(app: &Installed) -> Result<Vec<String>> {
    let (Some(bundle), Some(executable)) = (&app.path, &app.executable) else {
        return Ok(Vec::new());
    };
    let mut dwarfdump = Command::new("/usr/bin/xcrun");
    dwarfdump.args(["dwarfdump", "--uuid"]);
    let told = output(dwarfdump.arg(Path::new(bundle).join(executable)), QUICK)?;
    let told = String::from_utf8_lossy(&told);
    let builds = told.lines().filter_map(|line| line.strip_prefix("UUID: "));
    Ok(builds
        .filter_map(|line| line.split(' ').next())
        .map(str::to_owned)
        .collect())
}

const KEEPER: &str = "runningboardd";

fn processes_of_others(shown: &[u8], app: &str) -> BTreeSet<u64> {
    let mut ours = BTreeSet::new();
    let mut others = BTreeSet::new();
    for logged in logged_in(shown) {
        let path = logged.process_image_path.unwrap_or_default();
        if path.rsplit('/').next() != Some(KEEPER) {
            continue;
        }
        others.insert(logged.process);
        for (named, process) in apps_told_in(&logged.event_message.unwrap_or_default()) {
            match named == app {
                true => ours.insert(process),
                false => others.insert(process),
            };
        }
    }
    &others - &ours
}

/// runningboardd names a process as `[app<com.example.app((null))>:4711]`.
fn apps_told_in(message: &str) -> impl Iterator<Item = (&str, u64)> {
    message.split("app<").skip(1).filter_map(|told| {
        let (inside, after) = told.split_once(">:")?;
        let named = inside.split('(').next()?;
        let digits = after.find(|c: char| !c.is_ascii_digit());
        let process = after[..digits.unwrap_or(after.len())].parse().ok()?;
        Some((named, process))
    })
}

fn logged_in(shown: &[u8]) -> impl Iterator<Item = Logged> {
    let lines = shown.split(|byte| *byte == b'\n');
    lines.filter_map(|line| serde_json::from_slice(line).ok())
}

fn only_from(app: &str, installed: Option<Installed>) -> Result<String> {
    let executable = installed.and_then(|app| app.executable).ok_or_else(|| {
        crate::error::Error::new(
            crate::error::ErrorCode::NotFound,
            format!("アプリがデバイスにありません: {app}"),
        )
    })?;
    let quoted = executable.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("processImagePath ENDSWITH \"/{quoted}\""))
}

#[derive(Default)]
struct Strangers {
    builds: Vec<String>,
    processes: BTreeSet<u64>,
}

fn entries_in(shown: &[u8], min_level: Level, strangers: &Strangers) -> Vec<LogEntry> {
    let is_strange = |logged: &Logged| {
        let is_of_a_namesake = |build: &String| strangers.builds.contains(build);
        strangers.processes.contains(&logged.process)
            || logged.build.as_ref().is_some_and(is_of_a_namesake)
    };
    let entries = logged_in(shown)
        .filter(|logged| !is_strange(logged))
        .filter_map(|logged| {
            let level = match logged.message_type?.as_str() {
                "Error" | "Fault" => Level::Error,
                "Debug" => Level::Debug,
                _ => Level::Info,
            };
            let process = logged.process_image_path.unwrap_or_default();
            Some(LogEntry {
                at: logged.timestamp,
                level,
                process: process.rsplit('/').next().unwrap_or_default().into(),
                text: logged.event_message.filter(|text| !text.is_empty())?,
            })
        });
    entries.filter(|entry| entry.level >= min_level).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_names_the_system_and_whether_a_device_runs() {
        let listing = br#"{"devices":{
            "com.apple.CoreSimulator.SimRuntime.iOS-26-5":[
              {"udid":"A","name":"iPhone 17","state":"Booted","dataPath":"/d/A/data","isAvailable":true},
              {"udid":"B","name":"iPad mini","state":"Shutdown","dataPath":"/d/B/data"},
              {"udid":"C","name":"iPhone Air","state":"Booting","dataPath":"/d/C/data"}],
            "com.apple.CoreSimulator.SimRuntime.watchOS-11-0":[
              {"udid":"D","name":"Apple Watch","state":"Shutdown","dataPath":"/d/D/data"}]}}"#;
        let devices = devices_in(listing).unwrap();
        let told: Vec<_> = devices
            .iter()
            .map(|d| (d.id.as_str(), d.os.as_str(), d.power))
            .collect();
        assert_eq!(
            told,
            [
                ("A", "iOS 26.5", Power::On),
                ("B", "iOS 26.5", Power::Off),
                ("C", "iOS 26.5", Power::Starting),
            ]
        );
        assert!(devices_in(b"Install Started").is_err());
        let after_an_update = [b"Install Started\n".as_slice(), listing].concat();
        assert_eq!(devices_in(&after_an_update).unwrap(), devices);
    }

    #[test]
    fn log_lines_keep_their_level_and_drop_what_says_nothing() {
        let shown = br#"{"timestamp":"t1","messageType":"Default","eventMessage":"hello","processImagePath":"/a/b/My App"}
{"timestamp":"t2","messageType":"Fault","eventMessage":"crashed","processImagePath":"/a/b/My App"}
{"timestamp":"t3","messageType":"Debug","eventMessage":"noise","processImagePath":"/x"}
{"timestamp":"t4","eventType":"activityCreateEvent"}
{"count":4,"finished":1}"#;
        let entries = entries_in(shown, Level::Info, &Strangers::default());
        let told: Vec<_> = entries
            .iter()
            .map(|e| (e.at.as_str(), e.level, e.process.as_str(), e.text.as_str()))
            .collect();
        assert_eq!(
            told,
            [
                ("t1", Level::Info, "My App", "hello"),
                ("t2", Level::Error, "My App", "crashed"),
            ]
        );
        assert_eq!(
            entries_in(shown, Level::Error, &Strangers::default()).len(),
            1
        );
    }

    #[test]
    fn the_name_of_an_executable_cannot_end_the_predicate() {
        let app = Installed {
            kind: "User".into(),
            shown: None,
            name: None,
            executable: Some("a\" OR \\".into()),
            path: None,
        };
        assert_eq!(
            only_from("x", Some(app)).unwrap(),
            r#"processImagePath ENDSWITH "/a\" OR \\""#
        );
        assert!(only_from("x", None).is_err());
    }

    #[test]
    fn what_an_app_printed_is_read_from_its_end() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(printed(data.path(), "com.example.app").unwrap(), None);
        std::fs::create_dir(data.path().join("tmp")).unwrap();
        let at = |stream| {
            data.path()
                .join("tmp")
                .join(printed_name("com.example.app", stream))
        };
        std::fs::write(at("out"), "x".repeat(MAX_PRINTED as usize) + "end\n").unwrap();
        std::fs::write(at("err"), "fatal\n").unwrap();
        let printed = printed(data.path(), "com.example.app").unwrap().unwrap();
        assert!(printed.ends_with("end\nfatal\n"));
        assert_eq!(printed.len(), MAX_PRINTED as usize + "fatal\n".len());
    }

    #[test]
    fn what_an_app_with_the_same_executable_name_logged_is_left_out() {
        let line = |uuid: &str, text: &str| {
            format!(
                r#"{{"timestamp":"t","messageType":"Error","eventMessage":"{text}","processImagePath":"/left/behind/Runner.app/Runner","processImageUUID":"{uuid}"}}"#
            )
        };
        let shown = [
            line("AAAA", "ours"),
            line("BBBB", "theirs"),
            line("CCCC", "before"),
        ];
        let strangers = Strangers {
            builds: vec!["BBBB".into()],
            ..Strangers::default()
        };
        let entries = entries_in(shown.join("\n").as_bytes(), Level::Info, &strangers);
        let told: Vec<_> = entries.iter().map(|entry| entry.text.as_str()).collect();
        assert_eq!(told, ["ours", "before"]);
    }

    #[test]
    fn a_device_that_is_ending_is_not_starting() {
        let listing = br#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-5":[
              {"udid":"A","name":"iPhone 17","state":"Shutting Down","dataPath":"/d"}]}}"#;
        assert_ne!(devices_in(listing).unwrap()[0].power, Power::Starting);
    }

    #[test]
    fn what_an_app_logged_before_it_was_replaced_is_not_taken_for_ours() {
        let line = |process: u64, by: &str, text: &str| {
            format!(
                r#"{{"timestamp":"t","messageType":"Error","eventMessage":"{text}","processImagePath":"/x/{by}","processImageUUID":"{process}","processID":{process}}}"#
            )
        };
        let shown = [
            line(11, "Runner", "ours"),
            line(12, "Runner", "theirs"),
            line(13, "Runner", "unknown"),
            line(
                7,
                "runningboardd",
                "[app<com.example.one((null))>:11] Memory",
            ),
            line(
                7,
                "runningboardd",
                "process [app<com.example.one.dev((null))>:12] exited",
            ),
        ]
        .join("\n");
        let strangers = Strangers {
            processes: processes_of_others(shown.as_bytes(), "com.example.one"),
            ..Strangers::default()
        };
        let entries = entries_in(shown.as_bytes(), Level::Info, &strangers);
        let told: Vec<_> = entries.iter().map(|entry| entry.text.as_str()).collect();
        assert_eq!(told, ["ours", "unknown"]);
    }
}
