use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::phone::{Sought, find};
use super::{Button, Device, Element, Key, LogQuery, Phone, Platform, shots};
use crate::error::{Error, ErrorCode, Result};
use crate::frame::encode_png;
use crate::limits::MAX_TEXT_CHARS;
use crate::model::Level;
use crate::paths;

const PROTOCOL_VERSION: u32 = 1;
const DEFAULT_WAIT: Duration = Duration::from_secs(10);
const MOST_SECONDS: u64 = 3_600;
const LOOK_INTERVAL: Duration = Duration::from_millis(250);
const SWIPE: Duration = Duration::from_millis(300);
const DEFAULT_LOGS: Duration = Duration::from_secs(60);
const MOST_LOGS: usize = 200;

const HELP: &str = "\
Usage: mobile-preview-control [--device ID|NAME] [--repo PATH] COMMAND

Looks at and operates an iOS simulator or an Android emulator. Without --device
it takes the only one that runs. Answers with one JSON object on stdout.

  devices                       List the simulators and emulators
  boot DEVICE | shutdown DEVICE Start one without a window, or end it

  install PATH                  Install a .app (built for the simulator) or .apk
  apps                          List the apps that are not the system's
  launch APP                    Start an app afresh by its id
  terminate APP                 End an app
  open-url URL                  Open a web address or a deep link

  screenshot [--out FILE]       Save the screen as a PNG
  elements [--text TEXT]        List the elements of the app in front
  tap TARGET                    Tap an element or a place
  swipe X,Y X,Y                 Swipe from one place to another
  type TEXT|-                   Put text (or stdin) into the focused field
  press KEY                     home, back, lock, enter, backspace, tab, escape,
                                left, right, up, down
  wait TARGET [--gone] [--timeout-secs N]
                                Wait until an element is on the screen, or gone

  logs [--app APP] [--last-secs N] [--level debug|info|warning|error]
                                Print the newest log entries and what the app printed

TARGET is --id ID, --label LABEL, or for tap also --at X,Y. Places are in points
from the top left. Everything under \"app\" in an answer was written by the app.

Exit status: 0 done, 1 refused or not there, 2 wrong arguments, 3 unknown whether an
input arrived, 6 wait ran out.
";

#[derive(Debug, PartialEq)]
enum Target {
    Element(Sought),
    Place((f64, f64)),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Button(Button),
    Key(Key),
}

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    Devices,
    Boot(String),
    ShutDown(String),
    Install(PathBuf),
    Apps,
    Launch(String),
    Terminate(String),
    OpenUrl(String),
    Screenshot {
        out: Option<PathBuf>,
    },
    Elements {
        text: Option<String>,
    },
    Tap(Target),
    Swipe((f64, f64), (f64, f64)),
    Type(String),
    TypeStdin,
    Press(Press),
    Wait {
        sought: Sought,
        gone: bool,
        limit: Duration,
    },
    Logs(LogQuery),
}

#[derive(Debug, PartialEq)]
struct Invocation {
    device: Option<String>,
    repo: PathBuf,
    command: Command,
}

fn wrong(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidRequest, message)
}

struct Words {
    plain: Vec<String>,
    after_the_options: usize,
    options: Vec<(String, String)>,
    gone: bool,
    help: bool,
}

const OPTIONS: [&str; 11] = [
    "--device",
    "--repo",
    "--out",
    "--text",
    "--id",
    "--label",
    "--at",
    "--timeout-secs",
    "--app",
    "--last-secs",
    "--level",
];

impl Words {
    fn read(args: Vec<String>) -> Result<Words> {
        let mut words = Words {
            plain: Vec::new(),
            after_the_options: 0,
            options: Vec::new(),
            gone: false,
            help: false,
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--" => {
                    let before = words.plain.len();
                    words.plain.extend(args.by_ref());
                    words.after_the_options = words.plain.len() - before;
                }
                "--help" | "-h" => words.help = true,
                "--gone" => words.gone = true,
                option if OPTIONS.contains(&option) => {
                    if words.options.iter().any(|(name, _)| *name == arg) {
                        return Err(wrong(format!("{arg} が 2 回あります")));
                    }
                    let value = args.next();
                    let value = value.ok_or_else(|| wrong(format!("{arg} に値がありません")))?;
                    words.options.push((arg, value));
                }
                option if option.starts_with("--") => {
                    return Err(wrong(format!("知らないオプションです: {arg}")));
                }
                _ => words.plain.push(arg),
            }
        }
        Ok(words)
    }

    fn option(&mut self, name: &str) -> Option<String> {
        let at = self.options.iter().position(|(given, _)| given == name)?;
        Some(self.options.remove(at).1)
    }

    fn word(&mut self, what: &str) -> Result<String> {
        if self.plain.is_empty() {
            return Err(wrong(format!("{what} を指定してください")));
        }
        Ok(self.plain.remove(0))
    }

    fn seconds(&mut self, name: &str, default: Duration) -> Result<Duration> {
        let Some(given) = self.option(name) else {
            return Ok(default);
        };
        let seconds = given.parse().ok();
        seconds
            .filter(|seconds| (1..=MOST_SECONDS).contains(seconds))
            .map(Duration::from_secs)
            .ok_or_else(|| {
                wrong(format!(
                    "{name} は 1〜{MOST_SECONDS} で指定してください: {given}"
                ))
            })
    }

    fn sought(&mut self) -> Result<Option<Sought>> {
        match (self.option("--id"), self.option("--label")) {
            (Some(_), Some(_)) => Err(wrong("--id と --label は同時に使えません")),
            (Some(id), None) => Ok(Some(Sought::Id(id))),
            (None, Some(label)) => Ok(Some(Sought::Label(label))),
            (None, None) => Ok(None),
        }
    }

    fn command(&mut self) -> Result<Command> {
        let name = self.word("コマンド")?;
        let is_literal = self.after_the_options >= self.plain.len();
        Ok(match name.as_str() {
            "devices" => Command::Devices,
            "boot" => Command::Boot(self.word("デバイス")?),
            "shutdown" => Command::ShutDown(self.word("デバイス")?),
            "install" => Command::Install(self.word("アプリのパス")?.into()),
            "apps" => Command::Apps,
            "launch" => Command::Launch(self.word("アプリの ID")?),
            "terminate" => Command::Terminate(self.word("アプリの ID")?),
            "open-url" => Command::OpenUrl(url(self.word("URL")?)?),
            "screenshot" => Command::Screenshot {
                out: self.option("--out").map(PathBuf::from),
            },
            "elements" => Command::Elements {
                text: self.option("--text"),
            },
            "tap" => Command::Tap(match (self.sought()?, self.option("--at")) {
                (Some(sought), None) => Target::Element(sought),
                (None, Some(at)) => Target::Place(place(&at)?),
                _ => {
                    return Err(wrong(
                        "tap には --id、--label、--at のどれか 1 つが要ります",
                    ));
                }
            }),
            "swipe" => {
                let from = place(&self.word("始点")?)?;
                Command::Swipe(from, place(&self.word("終点")?)?)
            }
            "type" => match self.word("文字")? {
                text if text == "-" && !is_literal => Command::TypeStdin,
                text => Command::Type(text),
            },
            "press" => Command::Press(press(&self.word("キー")?)?),
            "wait" => Command::Wait {
                sought: self
                    .sought()?
                    .ok_or_else(|| wrong("wait には --id か --label が要ります"))?,
                gone: std::mem::take(&mut self.gone),
                limit: self.seconds("--timeout-secs", DEFAULT_WAIT)?,
            },
            "logs" => Command::Logs(LogQuery {
                last: self.seconds("--last-secs", DEFAULT_LOGS)?,
                min_level: match self.option("--level") {
                    Some(level) => log_level(&level)?,
                    None => Level::Info,
                },
                app: self.option("--app"),
            }),
            _ => return Err(wrong(format!("知らないコマンドです: {name}"))),
        })
    }

    fn check_all_was_used(&self) -> Result<()> {
        let mut left = self
            .plain
            .iter()
            .chain(self.options.iter().map(|(name, _)| name));
        match left.next() {
            Some(left) => Err(wrong(format!("このコマンドには使えません: {left}"))),
            None if self.gone => Err(wrong("このコマンドには使えません: --gone")),
            None => Ok(()),
        }
    }
}

fn parse(args: Vec<String>) -> Result<Invocation> {
    let mut words = Words::read(args)?;
    let device = words.option("--device");
    let repo = words.option("--repo").unwrap_or_else(|| ".".into()).into();
    let command = if words.help {
        Command::Help
    } else {
        let command = words.command()?;
        words.check_all_was_used()?;
        let names_its_object = matches!(command, Command::Boot(_) | Command::ShutDown(_));
        if device.is_some() && names_its_object {
            return Err(wrong("このコマンドに --device は使えません"));
        }
        command
    };
    Ok(Invocation {
        device,
        repo,
        command,
    })
}

fn place(text: &str) -> Result<(f64, f64)> {
    let numbers = text
        .split_once(',')
        .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
    numbers
        .filter(|(x, y): &(f64, f64)| x.is_finite() && y.is_finite())
        .ok_or_else(|| wrong(format!("場所は X,Y で指定してください: {text}")))
}

fn url(text: String) -> Result<String> {
    let scheme = text.split_once(':').map(|(scheme, _)| scheme);
    let is_scheme = |scheme: &str| {
        scheme.starts_with(|first: char| first.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
    };
    if scheme.is_some_and(is_scheme) {
        return Ok(text);
    }
    Err(wrong(format!(
        "URL は scheme: から指定してください: {text}"
    )))
}

fn press(name: &str) -> Result<Press> {
    Ok(match name {
        "home" => Press::Button(Button::Home),
        "back" => Press::Button(Button::Back),
        "lock" => Press::Button(Button::Lock),
        "enter" => Press::Key(Key::Enter),
        "backspace" => Press::Key(Key::Backspace),
        "tab" => Press::Key(Key::Tab),
        "escape" => Press::Key(Key::Escape),
        "left" => Press::Key(Key::Left),
        "right" => Press::Key(Key::Right),
        "up" => Press::Key(Key::Up),
        "down" => Press::Key(Key::Down),
        _ => return Err(wrong(format!("知らないキーです: {name}"))),
    })
}

fn log_level(name: &str) -> Result<Level> {
    Ok(match name {
        "debug" => Level::Debug,
        "info" => Level::Info,
        "warning" => Level::Warning,
        "error" => Level::Error,
        _ => return Err(wrong(format!("知らないレベルです: {name}"))),
    })
}

#[derive(Default)]
struct Answer {
    result: Value,
    app: Value,
}

impl Answer {
    fn json(self) -> Value {
        let mut json = json!({
            "protocol_version": PROTOCOL_VERSION,
            "ok": true,
            "result": self.result,
        });
        if !self.app.is_null() {
            json["app"] = self.app;
        }
        json
    }
}

fn is_text_of(element: &Element, wanted: &str) -> bool {
    let wanted = wanted.to_lowercase();
    [&element.label, &element.value, &element.id]
        .into_iter()
        .flatten()
        .any(|text| text.to_lowercase().contains(&wanted))
}

fn wait(phone: &mut dyn Phone, sought: &Sought, gone: bool, limit: Duration) -> Result<Answer> {
    let started = Instant::now();
    let mut has_looked = false;
    loop {
        let looked = phone.elements();
        has_looked |= looked.is_ok();
        let is_there = looked
            .as_ref()
            .is_ok_and(|elements| elements.iter().any(|element| element.is(sought)));
        if looked.is_ok() && is_there != gone {
            let waited = started.elapsed().as_millis() as u64;
            return Ok(Answer {
                result: json!({ "met": true, "waited_ms": waited }),
                ..Answer::default()
            });
        }
        let left = limit.saturating_sub(started.elapsed());
        thread::sleep(left.min(LOOK_INTERVAL));
        if started.elapsed() >= limit {
            if !has_looked {
                looked?;
            }
            let state = if gone {
                "消えません"
            } else {
                "現れません"
            };
            return Err(Error::new(
                ErrorCode::ConditionUnmet,
                format!("{} 秒待っても要素が{state}でした", limit.as_secs()),
            ));
        }
    }
}

fn tap(phone: &mut dyn Phone, target: Target) -> Result<Answer> {
    let (at, app) = match target {
        Target::Place(at) => (at, Value::Null),
        Target::Element(sought) => {
            let elements = phone.elements()?;
            let element = find(&elements, &sought)?;
            if !element.enabled {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "その要素は無効になっています",
                ));
            }
            (
                element.center_on(phone.size()),
                json!({ "element": element }),
            )
        }
    };
    phone.check_on_screen(at)?;
    phone.tap(at)?;
    Ok(Answer {
        result: json!({ "at": [at.0, at.1] }),
        app,
    })
}

fn screenshot(phone: &mut dyn Phone, repo: &Path, out: Option<PathBuf>) -> Result<Answer> {
    let image = phone.picture()?;
    let path = match out {
        Some(out) => {
            std::fs::write(&out, encode_png(&image)?).map_err(|error| {
                Error::new(
                    ErrorCode::Storage,
                    format!("{} に保存できません: {error}", out.display()),
                )
            })?;
            std::path::absolute(&out).unwrap_or(out)
        }
        None => shots::keep(&paths::identity_of(repo)?, &image)?,
    };
    let (width, height) = phone.size();
    Ok(Answer {
        result: json!({
            "path": path,
            "pixels": [image.width, image.height],
            "points": [width, height],
        }),
        ..Answer::default()
    })
}

fn logs(device: &Device, query: &LogQuery) -> Result<Answer> {
    let mut entries = device.logs(query)?;
    let omitted = entries.len().saturating_sub(MOST_LOGS);
    entries.drain(..omitted);
    for entry in &mut entries {
        entry.text = crate::redact::clip(&entry.text, MAX_TEXT_CHARS).0;
    }
    let printed = match &query.app {
        Some(app) => device.printed(app)?,
        None => None,
    };
    Ok(Answer {
        result: json!({ "omitted_older": omitted }),
        app: json!({ "log": entries, "printed": printed }),
    })
}

fn type_in(phone: &mut dyn Phone, text: &str) -> Result<Answer> {
    phone.insert(text)?;
    Ok(Answer::default())
}

fn read_stdin() -> Result<String> {
    let mut text = String::new();
    io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| wrong(format!("標準入力を読めません: {error}")))?;
    Ok(text)
}

fn on(device: &Device, repo: &Path, command: Command) -> Result<Answer> {
    let done = |()| Answer::default();
    match command {
        Command::Install(package) => {
            let wanted = match device.platform {
                Platform::Ios => "app",
                Platform::Android => "apk",
            };
            if package.extension().is_none_or(|kind| kind != wanted) || !package.exists() {
                return Err(wrong(format!(
                    "{} には既存の .{wanted} を指定してください: {}",
                    device.name,
                    package.display()
                )));
            }
            device.install(&package).map(done)
        }
        Command::Apps => Ok(Answer {
            app: json!({ "apps": device.apps()? }),
            ..Answer::default()
        }),
        Command::Launch(app) => device.launch(&app).map(done),
        Command::Terminate(app) => device.terminate(&app).map(done),
        Command::OpenUrl(url) => device.open_url(&url).map(done),
        Command::Logs(query) => logs(device, &query),
        Command::Help
        | Command::Devices
        | Command::Boot(_)
        | Command::ShutDown(_)
        | Command::TypeStdin => {
            unreachable!("these commands need no running device")
        }
        Command::Screenshot { out } => screenshot(&mut *device.connect()?, repo, out),
        Command::Elements { text } => {
            let mut elements = device.connect()?.elements()?;
            if let Some(text) = text {
                elements.retain(|element| is_text_of(element, &text));
            }
            Ok(Answer {
                app: json!({ "elements": elements }),
                ..Answer::default()
            })
        }
        Command::Tap(target) => tap(&mut *device.connect()?, target),
        Command::Swipe(from, to) => {
            let mut phone = device.connect()?;
            phone.check_on_screen(from)?;
            phone.check_on_screen(to)?;
            phone.swipe(from, to, SWIPE).map(done)
        }
        Command::Type(text) => type_in(&mut *device.connect()?, &text),
        Command::Press(press) => {
            let mut phone = device.connect()?;
            match press {
                Press::Button(button) => phone.press(button),
                Press::Key(key) => phone.key(key),
            }
            .map(done)
        }
        Command::Wait {
            sought,
            gone,
            limit,
        } => wait(&mut *device.connect()?, &sought, gone, limit),
    }
}

fn execute(invocation: Invocation) -> Result<Answer> {
    let Invocation {
        device,
        repo,
        command,
    } = invocation;
    let command = match command {
        Command::TypeStdin => Command::Type(read_stdin()?),
        command => command,
    };
    let found = super::devices();
    match command {
        Command::Devices => Ok(Answer {
            result: json!({ "devices": found.devices, "missing": found.missing }),
            ..Answer::default()
        }),
        Command::Boot(wanted) => {
            let device = found.choose(Some(&wanted))?;
            device.boot()?;
            Ok(Answer {
                result: json!({ "device": device.id }),
                ..Answer::default()
            })
        }
        Command::ShutDown(wanted) => {
            let device = found.choose(Some(&wanted))?;
            device.shut_down()?;
            Ok(Answer {
                result: json!({ "device": device.id }),
                ..Answer::default()
            })
        }
        command => {
            let device = found.choose(device.as_deref())?;
            let mut answer = on(&device, &repo, command)?;
            answer.result["device"] = json!(device.id);
            Ok(answer)
        }
    }
}

fn words(args: impl IntoIterator<Item = OsString>) -> Result<Vec<String>> {
    let word = |arg: OsString| {
        arg.into_string().map_err(|arg| {
            let arg = arg.to_string_lossy();
            wrong(format!("引数は UTF-8 で指定してください: {arg}"))
        })
    };
    args.into_iter().map(word).collect()
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let answered = words(args)
        .and_then(parse)
        .and_then(|invocation| match invocation.command {
            Command::Help => Ok(None),
            _ => execute(invocation).map(Some),
        });
    let (said, code) = match answered {
        Ok(None) => (HELP.trim_end().to_owned(), ExitCode::SUCCESS),
        Ok(Some(answer)) => (answer.json().to_string(), ExitCode::SUCCESS),
        Err(error) => {
            if error.code == ErrorCode::InvalidRequest {
                eprintln!("{error}\nmobile-preview-control --help で使い方を表示します");
            }
            let json = json!({
                "protocol_version": PROTOCOL_VERSION,
                "ok": false,
                "error": error,
            });
            (json.to_string(), ExitCode::from(error.exit_code()))
        }
    };
    match writeln!(io::stdout().lock(), "{said}") {
        Ok(()) => code,
        Err(error) => {
            eprintln!("出力できません: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::{FakePhone, element};
    use super::*;

    fn parsed(line: &[&str]) -> Result<Invocation> {
        parse(line.iter().map(|word| (*word).to_owned()).collect())
    }

    fn command(line: &[&str]) -> Command {
        parsed(line).unwrap().command
    }

    #[test]
    fn options_stand_on_either_side_of_the_command() {
        let both = parsed(&["--device", "iPhone 17", "tap", "--id", "save"]).unwrap();
        assert_eq!(
            both,
            parsed(&["tap", "--id", "save", "--device", "iPhone 17"]).unwrap()
        );
        assert_eq!(both.device.as_deref(), Some("iPhone 17"));
        assert_eq!(
            both.command,
            Command::Tap(Target::Element(Sought::Id("save".into())))
        );
    }

    #[test]
    fn a_command_takes_only_its_own_words() {
        for line in [
            &["tap"][..],
            &["tap", "--id", "a", "--at", "1,2"],
            &["tap", "--id", "a", "--label", "b"],
            &["tap", "--at", "NaN,1"],
            &["devices", "extra"],
            &["apps", "--gone"],
            &["swipe", "1,2"],
            &["press", "f1"],
            &["wait", "--timeout-secs", "5"],
            &["wait", "--id", "a", "--timeout-secs", "0"],
            &["open-url", "example.com"],
            &["logs", "--level", "loud"],
            &["launch", "a", "--id", "x"],
            &["screenshot", "--out"],
            &["--nope"],
            &["dance"],
            &[],
        ] {
            let error = parsed(line).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest, "{line:?}");
        }
        assert_eq!(command(&["dance", "--help"]), Command::Help);
    }

    #[test]
    fn text_may_look_like_an_option() {
        assert_eq!(
            command(&["type", "--", "--id"]),
            Command::Type("--id".into())
        );
        assert_eq!(command(&["type", "-"]), Command::TypeStdin);
    }

    #[test]
    fn places_urls_and_times_are_read() {
        assert_eq!(
            command(&["swipe", "1,2.5", "3, 4"]),
            Command::Swipe((1.0, 2.5), (3.0, 4.0))
        );
        assert_eq!(
            command(&["open-url", "myapp://x"]),
            Command::OpenUrl("myapp://x".into())
        );
        assert_eq!(
            command(&["wait", "--label", "OK", "--gone", "--timeout-secs", "3"]),
            Command::Wait {
                sought: Sought::Label("OK".into()),
                gone: true,
                limit: Duration::from_secs(3),
            }
        );
    }

    #[test]
    fn a_wait_looks_for_the_last_time_before_its_limit() {
        let save = element("save", (0.0, 0.0, 10.0, 10.0));
        let mut phone = FakePhone {
            looks: [Vec::new(), vec![save]].into(),
            ..FakePhone::default()
        };
        let sought = Sought::Id("save".into());
        let limit = Duration::from_millis(20);
        let error = wait(&mut phone, &sought, false, limit).err().unwrap();
        assert_eq!(error.code, ErrorCode::ConditionUnmet);
        assert!(wait(&mut phone, &sought, false, limit).is_ok());
    }

    #[test]
    fn a_tap_goes_to_the_part_of_an_element_that_is_on_the_screen() {
        let mut phone = FakePhone {
            looks: [vec![element("last", (0.0, 780.0, 400.0, 100.0))]].into(),
            ..FakePhone::default()
        };
        let last = Target::Element(Sought::Id("last".into()));
        assert!(tap(&mut phone, last).is_ok());
        assert_eq!(phone.given.lock().unwrap()[0], "Down 200,790");
    }

    #[test]
    fn a_device_is_named_once_where_it_is_the_object_of_the_command() {
        for line in [
            ["--device", "A", "shutdown", "B"],
            ["--device", "A", "boot", "B"],
        ] {
            let error = parsed(&line).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest, "{line:?}");
        }
        assert_eq!(command(&["shutdown", "B"]), Command::ShutDown("B".into()));
    }

    #[test]
    fn a_dash_after_the_end_of_the_options_is_a_dash() {
        assert_eq!(command(&["type", "--", "-"]), Command::Type("-".into()));
    }

    #[test]
    fn a_wait_whose_last_look_fails_has_still_run_out() {
        let looking = |looks| FakePhone {
            looks_that_succeed: Some(looks),
            ..FakePhone::default()
        };
        let sought = Sought::Id("save".into());
        let limit = LOOK_INTERVAL + Duration::from_millis(100);
        let code = |looks| {
            let waited = wait(&mut looking(looks), &sought, false, limit);
            waited.err().unwrap().code
        };
        assert_eq!(code(1), ErrorCode::ConditionUnmet);
        assert_eq!(code(0), ErrorCode::Unavailable);
    }

    #[test]
    fn the_list_of_devices_does_not_mind_a_device() {
        let asked = parsed(&["--device", "A", "devices"]).unwrap();
        assert_eq!(asked.command, Command::Devices);
    }
}
