use std::fs::{File, OpenOptions};
use std::io::{Read, Seek};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::phone::{Button, Element, Key, Phone, Touch, on_screen};
use super::program::output;
use super::{App, Device, Handle, LogEntry, LogQuery, Platform, Power, unavailable};
use crate::error::{Error, ErrorCode, Result};
use crate::frame::Rgba;
use crate::limits::MAX_IMAGE_SIDE;
use crate::model::{CssRect, Level};

const QUICK: Duration = Duration::from_secs(30);
const SLOW: Duration = Duration::from_secs(180);
const BOOT_LOOK_INTERVAL: Duration = Duration::from_millis(500);
const PICTURE_PAUSE: Duration = Duration::from_millis(100);
/// Android draws one point as one pixel at this density.
const POINTS_PER_INCH: f64 = 160.0;
const BYTES_PER_PIXEL: usize = 4;
const MOST_SAID: usize = 600;
const HEADER: usize = 16;
const RGBA_8888: u32 = 1;

struct Tools {
    adb: PathBuf,
    emulator: PathBuf,
}

fn tools() -> Result<Tools> {
    let named = ["ANDROID_HOME", "ANDROID_SDK_ROOT"].map(std::env::var_os);
    let usual = ["Library/Android/sdk", "Android/Sdk"];
    let usual = usual.map(|place| dirs::home_dir().map(|home| home.join(place)));
    let sdks = named.into_iter().flatten().map(PathBuf::from);
    for sdk in sdks.chain(usual.into_iter().flatten()) {
        let tools = Tools {
            adb: sdk.join("platform-tools/adb"),
            emulator: sdk.join("emulator/emulator"),
        };
        if tools.adb.is_file() && tools.emulator.is_file() {
            return Ok(tools);
        }
    }
    Err(unavailable(
        "Android SDK の platform-tools と emulator が見つかりません（ANDROID_HOME で場所を指定できます）",
    ))
}

impl Tools {
    fn on(&self, serial: &str, words: &[&str]) -> Command {
        let mut command = Command::new(&self.adb);
        command.args(["-s", serial]).args(words);
        command
    }
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn devices() -> Result<Vec<Device>> {
    let tools = tools()?;
    let known = output(Command::new(&tools.emulator).arg("-list-avds"), QUICK)?;
    let attached = text(output(Command::new(&tools.adb).arg("devices"), QUICK)?);
    let name_of =
        |serial: &str| output(&mut tools.on(serial, &["emu", "avd", "name"]), QUICK).map(text);
    let running = running_in(&attached, name_of, |serial| has_booted(&tools, serial));
    Ok(listing(&text(known), &running))
}

struct Running {
    serial: String,
    name: String,
    is_on: bool,
}

fn running_in(
    attached: &str,
    name_of: impl Fn(&str) -> Result<String>,
    has_booted: impl Fn(&str) -> Result<bool>,
) -> Vec<Running> {
    let mut running = Vec::new();
    for (serial, is_ready) in emulators_in(attached) {
        let named = name_of(serial).ok();
        let name = named.as_deref().and_then(|named| named.lines().next());
        running.push(Running {
            serial: serial.to_owned(),
            name: name.unwrap_or(serial).trim().to_owned(),
            is_on: name.is_some() && is_ready && has_booted(serial).unwrap_or(false),
        });
    }
    running
}

fn listing(known: &str, running: &[Running]) -> Vec<Device> {
    let is_off = |name: &&str| running.iter().all(|running| running.name != **name);
    let known = known.lines().map(str::trim).filter(|name| is_avd(name));
    let off = known.filter(is_off).map(|name| Device {
        id: name.into(),
        name: name.into(),
        os: "Android".into(),
        platform: Platform::Android,
        power: Power::Off,
        handle: Handle::Emulator { serial: None },
    });
    let on = running.iter().map(|emulator| {
        let Running {
            serial,
            name,
            is_on,
        } = emulator;
        let namesakes = running.iter().filter(|other| other.name == *name);
        let id = match namesakes.count() {
            1 => name,
            _ => serial,
        };
        Device {
            id: id.clone(),
            name: name.clone(),
            os: "Android".into(),
            platform: Platform::Android,
            power: if *is_on { Power::On } else { Power::Starting },
            handle: Handle::Emulator {
                serial: Some(serial.clone()),
            },
        }
    });
    off.chain(on).collect()
}

/// The emulator mixes its own messages, such as `INFO | …`, into the list.
fn is_avd(line: &str) -> bool {
    !line.is_empty()
        && line
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-()".contains(&byte))
}

fn emulators_in(attached: &str) -> Vec<(&str, bool)> {
    let lines = attached.lines().filter_map(|line| line.split_once('\t'));
    lines
        .filter(|(serial, _)| serial.starts_with("emulator-"))
        .map(|(serial, state)| (serial, state.trim() == "device"))
        .collect()
}

fn has_booted(tools: &Tools, serial: &str) -> Result<bool> {
    let words = ["shell", "getprop", "sys.boot_completed"];
    Ok(text(output(&mut tools.on(serial, &words), QUICK)?).trim() == "1")
}

pub fn boot(device: &Device) -> Result<()> {
    if device.power == Power::Off {
        let mut emulator = Command::new(tools()?.emulator);
        emulator.args(["-avd", &device.id, "-no-window"]);
        return start_and_wait(&mut emulator, || is_on(device), SLOW);
    }
    wait_until_on(|| is_on(device), SLOW)
}

fn is_on(device: &Device) -> Result<bool> {
    let found = devices()?.into_iter().find(|found| found.id == device.id);
    Ok(found.is_some_and(|found| found.power == Power::On))
}

fn start_and_wait(
    emulator: &mut Command,
    mut is_on: impl FnMut() -> Result<bool>,
    limit: Duration,
) -> Result<()> {
    let failed = |error: std::io::Error| unavailable(format!("emulator を起動できません: {error}"));
    let mut said = nameless_file().map_err(failed)?;
    let mut started = emulator
        .stdin(Stdio::null())
        .stdout(said.try_clone().map_err(failed)?)
        .stderr(said.try_clone().map_err(failed)?)
        .process_group(0)
        .spawn()
        .map_err(failed)?;
    let mut ended = None;
    let looked = wait_until_on(
        || {
            let is_on = is_on()?;
            ended = started.try_wait().map_err(failed)?;
            match ended {
                Some(status) if !is_on => {
                    let mut end = Vec::new();
                    said.rewind()
                        .and_then(|()| said.read_to_end(&mut end))
                        .map_err(failed)?;
                    let end = text(end);
                    let from = end
                        .char_indices()
                        .rev()
                        .nth(MOST_SAID)
                        .map_or(0, |(at, _)| at);
                    Err(unavailable(format!(
                        "emulator が終了しました（{status}）: {}",
                        end[from..].trim()
                    )))
                }
                _ => Ok(is_on),
            }
        },
        limit,
    );
    if ended.is_none() {
        thread::spawn(move || started.wait());
    }
    looked
}

fn nameless_file() -> std::io::Result<File> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.unwrap_or_default().as_nanos();
    let path = std::env::temp_dir().join(format!("noa-emulator-{}-{now}", std::process::id()));
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

fn wait_until_on(mut is_on: impl FnMut() -> Result<bool>, limit: Duration) -> Result<()> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if is_on()? {
            return Ok(());
        }
        thread::sleep(BOOT_LOOK_INTERVAL);
    }
    Err(Error::new(
        ErrorCode::Timeout,
        format!("{} 秒以内に起動しませんでした", limit.as_secs()),
    ))
}

fn serial(device: &Device) -> Result<&str> {
    match &device.handle {
        Handle::Emulator {
            serial: Some(serial),
        } => Ok(serial),
        _ => Err(Error::new(
            ErrorCode::Conflict,
            format!("{} は起動していません", device.name),
        )),
    }
}

pub fn shut_down(device: &Device) -> Result<()> {
    output(&mut tools()?.on(serial(device)?, &["emu", "kill"]), QUICK).map(drop)
}

fn shell(device: &Device, script: &str, limit: Duration) -> Result<String> {
    let mut command = tools()?.on(serial(device)?, &["shell", script]);
    output(&mut command, limit).map(text)
}

/// One word for the device's shell, which `adb shell` hands its words to unquoted.
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

pub fn install(device: &Device, package: &Path) -> Result<()> {
    let mut command = tools()?.on(serial(device)?, &["install", "-r"]);
    output(command.arg(package), SLOW).map(drop)
}

pub fn apps(device: &Device) -> Result<Vec<App>> {
    let listed = shell(device, "pm list packages -3", QUICK)?;
    let ids = listed
        .lines()
        .filter_map(|line| line.strip_prefix("package:"));
    Ok(ids
        .map(|id| App {
            id: id.trim().into(),
            name: String::new(),
        })
        .collect())
}

pub fn launch(device: &Device, app: &str) -> Result<()> {
    let script = format!(
        "cmd package query-activities --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER {}",
        quoted(app)
    );
    let found = shell(device, &script, QUICK)?;
    let activity = launcher_in(&found, app).ok_or_else(|| {
        Error::new(
            ErrorCode::NotFound,
            format!("起動できるアプリがデバイスにありません: {app}"),
        )
    })?;
    start(device, &format!("am start -S -W -n {}", quoted(activity)))
}

fn launcher_in<'a>(found: &'a str, app: &str) -> Option<&'a str> {
    let of_the_app = format!("{app}/");
    let mut lines = found.lines().map(str::trim);
    lines.find(|line| line.starts_with(&of_the_app))
}

fn start(device: &Device, script: &str) -> Result<()> {
    let said = shell(device, script, QUICK)?;
    match said.lines().find(|line| line.starts_with("Error")) {
        Some(reason) => Err(unavailable(format!("起動できません: {reason}"))),
        None => Ok(()),
    }
}

pub fn terminate(device: &Device, app: &str) -> Result<()> {
    uid_of(device, app)?;
    shell(device, &format!("am force-stop {}", quoted(app)), QUICK).map(drop)
}

pub fn open_url(device: &Device, url: &str) -> Result<()> {
    let script = format!(
        "am start -W -a android.intent.action.VIEW -d {}",
        quoted(url)
    );
    start(device, &script)
}

pub fn logs(device: &Device, query: &LogQuery) -> Result<Vec<LogEntry>> {
    let level = match query.min_level {
        Level::Debug => "V",
        Level::Info => "I",
        Level::Warning => "W",
        Level::Error => "E",
    };
    let mut only = String::new();
    if let Some(app) = &query.app {
        let uid = uid_of(device, app)?;
        only = format!("--uid={uid}");
    }
    let since = format!("$(($(date +%s)-{})).0", query.last.as_secs());
    let script = format!("logcat -d -v threadtime -v year -T \"{since}\" {only} '*:{level}'");
    Ok(entries_in(&shell(device, &script, SLOW)?))
}

fn uid_of(device: &Device, app: &str) -> Result<String> {
    let script = format!("pm list packages -U {}", quoted(app));
    let listed = shell(device, &script, QUICK)?;
    uid_in(&listed, app).map(str::to_owned).ok_or_else(|| {
        Error::new(
            ErrorCode::NotFound,
            format!("アプリがデバイスにありません: {app}"),
        )
    })
}

fn uid_in<'a>(listed: &'a str, app: &str) -> Option<&'a str> {
    let of_the_app = format!("package:{app} uid:");
    let uid = listed
        .lines()
        .find_map(|line| line.strip_prefix(&of_the_app))?;
    let uid = uid.trim().split(',').next()?;
    uid.bytes().all(|byte| byte.is_ascii_digit()).then_some(uid)
}

/// `2026-12-30 13:39:06.504  2822  3786 D SettingsSliceProvider: message`
fn entries_in(logged: &str) -> Vec<LogEntry> {
    let entry = |line: &str| {
        let mut rest = line;
        let mut word = || {
            let (word, after) = rest.trim_start().split_once(' ')?;
            rest = after;
            Some(word)
        };
        let (date, time, _pid, _thread, level) = (word()?, word()?, word()?, word()?, word()?);
        let level = match level {
            "V" | "D" => Level::Debug,
            "I" => Level::Info,
            "W" => Level::Warning,
            "E" | "F" => Level::Error,
            _ => return None,
        };
        let (process, text) = rest.split_once(": ").unwrap_or((rest, ""));
        Some(LogEntry {
            at: format!("{date} {time}"),
            level,
            process: process.trim().trim_end_matches(':').into(),
            text: text.into(),
        })
    };
    logged.lines().filter_map(entry).collect()
}

pub fn connect(device: &Device) -> Result<Box<dyn Phone>> {
    let density = shell(device, "wm density", QUICK)?;
    let density = last_number(&density).ok_or_else(|| unavailable("画面の密度を読めません"))?;
    let mut phone = Emulator {
        device: device.clone(),
        scale: density / POINTS_PER_INCH,
        size: (0.0, 0.0),
        shown: None,
    };
    phone.picture()?;
    Ok(Box::new(phone))
}

/// `wm density` prints the physical density and then an override, which holds.
fn last_number(said: &str) -> Option<f64> {
    let (_, number) = said.trim().rsplit_once(' ')?;
    number.parse().ok().filter(|number| *number > 0.0)
}

struct Emulator {
    device: Device,
    scale: f64,
    size: (f64, f64),
    shown: Option<Rgba>,
}

impl Emulator {
    fn input(&self, words: &str) -> Result<()> {
        shell(&self.device, &format!("input {words}"), QUICK).map(drop)
    }

    fn pixels(&self, (x, y): (f64, f64)) -> String {
        let pixel = |at: f64, side: f64| {
            let last = (side * self.scale).round() - 1.0;
            (at * self.scale).floor().clamp(0.0, last)
        };
        format!("{} {}", pixel(x, self.size.0), pixel(y, self.size.1))
    }

    fn take(&mut self) -> Result<Rgba> {
        let command = &mut tools()?.on(serial(&self.device)?, &["exec-out", "screencap"]);
        let image = picture_in(output(command, QUICK)?)?;
        let points = |pixels: u32| f64::from(pixels) / self.scale;
        self.size = (points(image.width), points(image.height));
        Ok(image)
    }
}

fn picture_in(mut raw: Vec<u8>) -> Result<Rgba> {
    let word = |at: usize| {
        let bytes = raw.get(at * 4..at * 4 + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    let sides = (word(0), word(1), word(2));
    let (Some(width @ 1..=MAX_IMAGE_SIDE), Some(height @ 1..=MAX_IMAGE_SIDE), Some(RGBA_8888)) =
        sides
    else {
        return Err(unavailable("画面の画像を読めません"));
    };
    if raw.len() != HEADER + width as usize * height as usize * BYTES_PER_PIXEL {
        return Err(unavailable("画面の画像が途中で終わっています"));
    }
    raw.drain(..HEADER);
    Ok(Rgba {
        width,
        height,
        pixels: raw,
    })
}

impl Phone for Emulator {
    fn size(&self) -> (f64, f64) {
        self.size
    }

    fn picture(&mut self) -> Result<Rgba> {
        self.take()
    }

    fn new_picture(&mut self) -> Result<Option<Rgba>> {
        let image = self.take()?;
        if self.shown.as_ref() == Some(&image) {
            return Ok(None);
        }
        self.shown = Some(image.clone());
        Ok(Some(image))
    }

    fn pause(&self) -> Duration {
        PICTURE_PAUSE
    }

    fn touch(&mut self, touch: Touch, at: (f64, f64)) -> Result<()> {
        let action = match touch {
            Touch::Down => "DOWN",
            Touch::Move => "MOVE",
            Touch::Up => "UP",
        };
        self.input(&format!("motionevent {action} {}", self.pixels(at)))
    }

    fn tap(&mut self, at: (f64, f64)) -> Result<()> {
        self.input(&format!("tap {}", self.pixels(at)))
    }

    fn swipe(&mut self, from: (f64, f64), to: (f64, f64), time: Duration) -> Result<()> {
        let (from, to) = (self.pixels(from), self.pixels(to));
        self.input(&format!("swipe {from} {to} {}", time.as_millis()))
    }

    fn press(&mut self, button: Button) -> Result<()> {
        self.input(match button {
            Button::Home => "keyevent HOME",
            Button::Back => "keyevent BACK",
            Button::Lock => "keyevent POWER",
        })
    }

    fn key(&mut self, key: Key) -> Result<()> {
        self.input(match key {
            Key::Enter => "keyevent ENTER",
            Key::Backspace => "keyevent DEL",
            Key::Tab => "keyevent TAB",
            Key::Escape => "keyevent ESCAPE",
            Key::Left => "keyevent DPAD_LEFT",
            Key::Right => "keyevent DPAD_RIGHT",
            Key::Up => "keyevent DPAD_UP",
            Key::Down => "keyevent DPAD_DOWN",
        })
    }

    fn type_keys(&mut self, text: &str) -> Result<()> {
        for stroke in strokes_of(text)? {
            match stroke {
                Stroke::Key(key) => self.key(key)?,
                Stroke::Word(word) => self.input(&format!("text {}", quoted(&word)))?,
            }
        }
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<()> {
        self.type_keys(text)
    }

    fn elements(&mut self) -> Result<Vec<Element>> {
        let mut command = tools()?.on(
            serial(&self.device)?,
            &["exec-out", "uiautomator", "dump", "/dev/tty"],
        );
        elements_shown(&text(output(&mut command, QUICK)?), self.scale, self.size)
    }
}

fn elements_shown(dump: &str, scale: f64, size: (f64, f64)) -> Result<Vec<Element>> {
    Ok(on_screen(elements_in(dump, scale)?, size))
}

#[derive(Debug, PartialEq)]
enum Stroke {
    Key(Key),
    Word(String),
}

fn strokes_of(text: &str) -> Result<Vec<Stroke>> {
    let text = text.replace("\r\n", "\n");
    let has_a_key = |c: char| matches!(c, '\n' | '\t' | ' '..='~');
    if !text.chars().all(has_a_key) {
        return Err(Error::new(
            ErrorCode::InvalidRequest,
            "Android には ASCII の文字、タブ、改行だけを入力できます。adb の input が他の文字を受け付けません",
        ));
    }
    let mut strokes = Vec::new();
    for (at, line) in text.split('\n').enumerate() {
        if at > 0 {
            strokes.push(Stroke::Key(Key::Enter));
        }
        for (at, cell) in line.split('\t').enumerate() {
            if at > 0 {
                strokes.push(Stroke::Key(Key::Tab));
            }
            strokes.extend(words_for_input(cell).into_iter().map(Stroke::Word));
        }
    }
    Ok(strokes)
}

fn words_for_input(line: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    for typed in line.chars() {
        let word = words.last().map_or("", String::as_str);
        if typed == 's' && word.ends_with('%') {
            words.push(String::new());
        }
        let word = words.last_mut().expect("there is always a word");
        match typed {
            ' ' => word.push_str("%s"),
            _ => word.push(typed),
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

fn elements_in(dump: &str, scale: f64) -> Result<Vec<Element>> {
    if !dump.contains("<hierarchy") {
        let said: String = dump.trim().chars().take(200).collect();
        return Err(unavailable(format!("画面の要素を読めません: {said}")));
    }
    let mut elements = Vec::new();
    let mut depth = 0;
    for tag in dump.split('<').skip(1) {
        if tag.starts_with("/node") {
            depth -= 1;
        } else if let Some(attributes) = tag.strip_prefix("node ") {
            elements.extend(element_of(attributes, depth, scale));
            let ends_itself = attributes.trim_end().ends_with("/>");
            depth += usize::from(!ends_itself);
        }
    }
    Ok(elements)
}

fn element_of(attributes: &str, depth: usize, scale: f64) -> Option<Element> {
    let given = |name: &str| {
        let start = format!(" {name}=\"");
        let (_, value) = attributes.split_once(&start)?;
        let (value, _) = value.split_once('"')?;
        Some(unescaped(value)).filter(|value| !value.is_empty())
    };
    let class = given("class")?;
    let is_password = given("password").as_deref() == Some("true");
    let text = given("text").filter(|_| !is_password);
    let is_field = class.ends_with("EditText");
    let (label, value) = match (given("content-desc"), text) {
        (Some(described), text) => (Some(described), text),
        (None, text) if is_field => (given("hint"), text),
        (None, text) => (text, None),
    };
    Some(Element {
        role: class.rsplit('.').next().unwrap_or(&class).into(),
        label,
        value,
        id: given("resource-id"),
        rect: rect_of(&given("bounds")?, scale)?,
        enabled: given("enabled").as_deref() != Some("false"),
        depth,
    })
}

/// `[left,top][right,bottom]` in pixels.
fn rect_of(bounds: &str, scale: f64) -> Option<CssRect> {
    let numbers = bounds
        .split(['[', ',', ']'])
        .filter(|part| !part.is_empty());
    let numbers: Option<Vec<f64>> = numbers.map(|n| n.parse().ok()).collect();
    let [left, top, right, bottom] = numbers?[..] else {
        return None;
    };
    Some(CssRect {
        x: left / scale,
        y: top / scale,
        width: (right - left) / scale,
        height: (bottom - top) / scale,
    })
}

fn unescaped(value: &str) -> String {
    let mut parts = value.split('&');
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let Some((name, after)) = part.split_once(';') else {
            plain.push('&');
            plain.push_str(part);
            continue;
        };
        let named = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name
                .strip_prefix('#')
                .and_then(|number| number.parse().ok())
                .and_then(char::from_u32),
        };
        plain.extend(named);
        plain.push_str(after);
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_emulators_are_taken_from_what_is_attached() {
        let attached = "List of devices attached\nemulator-5554\tdevice\nR5CT\tdevice\nemulator-5556\toffline\n\n";
        assert_eq!(
            emulators_in(attached),
            [("emulator-5554", true), ("emulator-5556", false)]
        );
        assert!(is_avd("Pixel_9_API_36"));
        assert!(!is_avd("INFO    | Storing crashdata in: /tmp"));
    }

    #[test]
    fn a_word_stays_one_word_in_the_shell_of_the_device() {
        assert_eq!(quoted("a b;$(x)"), "'a b;$(x)'");
        assert_eq!(quoted("it's"), r"'it'\''s'");
    }

    #[test]
    fn a_screen_capture_is_taken_whole_or_not_at_all() {
        let mut raw: Vec<u8> = [2u32, 1, 1, 1]
            .iter()
            .flat_map(|n| n.to_le_bytes())
            .collect();
        raw.extend([1, 2, 3, 255, 4, 5, 6, 255]);
        let image = picture_in(raw.clone()).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.pixels, [1, 2, 3, 255, 4, 5, 6, 255]);
        raw.pop();
        assert!(picture_in(raw).is_err());
        assert!(picture_in(b"error: closed".to_vec()).is_err());
        assert!(picture_in(vec![0xff; 16]).is_err());
    }

    #[test]
    fn a_dump_becomes_elements_in_points() {
        let dump = r#"<?xml version='1.0'?><hierarchy rotation="0"><node index="0" text="" resource-id="" class="android.widget.FrameLayout" content-desc="" enabled="true" password="false" bounds="[0,0][1080,2400]" hint=""><node index="0" text="A &amp; B&#10;C" resource-id="app:id/save" class="android.widget.Button" content-desc="" enabled="false" password="false" bounds="[210,420][420,840]" hint="" /><node index="1" text="hunter2" resource-id="" class="android.widget.EditText" content-desc="" enabled="true" password="true" bounds="[0,0][10,10]" hint="Password" /></node></hierarchy>UI hierchary dumped to: /dev/tty"#;
        let elements = elements_in(dump, 2.625).unwrap();
        assert_eq!(elements.len(), 3);
        assert_eq!(
            elements.iter().map(|e| e.depth).collect::<Vec<_>>(),
            [0, 1, 1]
        );
        let save = &elements[1];
        assert_eq!(
            (save.role.as_str(), save.label.as_deref()),
            ("Button", Some("A & B\nC"))
        );
        assert_eq!(
            (save.id.as_deref(), save.enabled),
            (Some("app:id/save"), false)
        );
        assert_eq!((save.rect.x, save.rect.width), (80.0, 80.0));
        let password = &elements[2];
        assert_eq!(password.label.as_deref(), Some("Password"));
        assert_eq!(password.value, None);
        assert!(elements_in("ERROR: could not get idle state.", 1.0).is_err());
    }

    #[test]
    fn log_lines_are_read_with_their_tag() {
        let logged = "--------- beginning of main\n2026-12-30 13:39:06.504  2822  3786 E AndroidRuntime: FATAL EXCEPTION: main\n2026-12-30 13:39:06.509   655  1011 D Tag With Space: a: b\n";
        let entries = entries_in(logged);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, Level::Error);
        assert_eq!(entries[0].process, "AndroidRuntime");
        assert_eq!(entries[0].text, "FATAL EXCEPTION: main");
        assert_eq!(entries[1].process, "Tag With Space");
        assert_eq!(entries[1].text, "a: b");
    }

    #[test]
    fn an_app_is_told_by_its_own_uid() {
        let listed = "package:com.a.b.c uid:10051\npackage:com.a.b uid:10007\n";
        assert_eq!(uid_in(listed, "com.a.b"), Some("10007"));
        assert_eq!(uid_in(listed, "com.a"), None);
    }

    #[test]
    fn an_override_of_the_density_holds() {
        assert_eq!(last_number("Physical density: 420\n"), Some(420.0));
        assert_eq!(
            last_number("Physical density: 420\nOverride density: 320\n"),
            Some(320.0)
        );
        assert_eq!(last_number("error"), None);
    }

    const TWO: &str = "emulator-5554\tdevice\nemulator-5556\tdevice\n";

    #[test]
    fn two_emulators_of_one_avd_are_two_devices() {
        let running = running_in(TWO, |_| Ok("Pixel_9\nOK\n".into()), |_| Ok(true));
        let devices = listing("Pixel_9\nTablet\n", &running);
        let serial = |device: &Device| serial(device).map(str::to_owned).ok();
        let on: Vec<_> = devices.iter().filter(|d| d.power == Power::On).collect();
        let serials: Vec<_> = on.iter().filter_map(|device| serial(device)).collect();
        assert_eq!(serials, ["emulator-5554", "emulator-5556"]);
        assert_ne!(on[0].id, on[1].id);
        assert_eq!(devices.len(), 3);
        let error = super::super::choose(&devices, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
    }

    #[test]
    fn an_emulator_that_does_not_answer_yet_hides_no_other_device() {
        let name = |serial: &str| Ok(format!("avd-of-{serial}\nOK\n"));
        let booted = |serial: &str| match serial {
            "emulator-5554" => Err(unavailable("closed")),
            _ => Ok(true),
        };
        let devices = listing("Off\n", &running_in(TWO, name, booted));
        let told: Vec<_> = devices.into_iter().map(|d| (d.id, d.power)).collect();
        assert_eq!(
            told,
            [
                ("Off".into(), Power::Off),
                ("avd-of-emulator-5554".into(), Power::Starting),
                ("avd-of-emulator-5556".into(), Power::On),
            ]
        );
    }

    #[test]
    fn a_wide_dialog_on_an_upright_screen_is_read() {
        let dump = r#"<hierarchy rotation="0"><node index="0" class="android.widget.FrameLayout" bounds="[63,900][1017,1500]"><node index="0" class="android.widget.Button" text="Yes" bounds="[800,1350][970,1480]" /></node></hierarchy>"#;
        let elements = elements_in(dump, 2.625).unwrap();
        assert_eq!(elements[1].label.as_deref(), Some("Yes"));
    }

    #[test]
    fn a_percent_sign_before_an_s_is_typed_as_it_stands() {
        let read_by_android = |word: &String| word.replace("%s", " ");
        for text in ["100%safe", "%s", "a %s b", "%%ss", "a b", "%"] {
            let typed: String = words_for_input(text).iter().map(read_by_android).collect();
            assert_eq!(typed, text);
        }
        assert!(words_for_input("").is_empty());
    }

    #[test]
    fn of_several_launchers_the_first_is_started() {
        let said = "2 activities found:\n  Activity #0:\n    priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=false\n    com.example.droid/.Main\n  Activity #1:\n    priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=false\n    com.example.droid/.Leaks\n";
        assert_eq!(
            launcher_in(said, "com.example.droid"),
            Some("com.example.droid/.Main")
        );
        assert_eq!(
            launcher_in("No activities found\n", "com.example.droid"),
            None
        );
    }

    #[test]
    fn an_emulator_that_ends_at_once_says_why() {
        let mut emulator = Command::new("/bin/sh");
        emulator.args(["-c", "echo 'PANIC: Missing system image'; exit 1"]);
        let limit = Duration::from_secs(3);
        let error = start_and_wait(&mut emulator, || Ok(false), limit).unwrap_err();
        assert!(error.message.contains("Missing system image"), "{error}");
        assert_eq!(error.code, ErrorCode::Unavailable);
    }

    #[test]
    fn what_a_web_view_keeps_out_of_sight_is_not_on_the_screen() {
        let dump = r#"<hierarchy rotation="0"><node index="0" class="android.webkit.WebView" bounds="[0,0][1080,2400]"><node index="0" class="android.widget.Button" text="web in" bounds="[21,2280][165,2340]" /><node index="1" class="android.widget.Button" text="web below" bounds="[0,0][0,0]" /><node index="2" class="android.widget.Button" text="web above" bounds="[0,-100][1080,0]" /></node></hierarchy>"#;
        let shown = elements_shown(dump, 2.625, (411.4, 914.3)).unwrap();
        let labels: Vec<_> = shown.iter().filter_map(|e| e.label.as_deref()).collect();
        assert_eq!(labels, ["web in"]);
    }

    #[test]
    fn tabs_and_the_line_ends_of_windows_are_typed_with_their_keys() {
        let word = |word: &str| Stroke::Word(word.into());
        assert_eq!(
            strokes_of("a\tb c\r\nd\n").unwrap(),
            [
                word("a"),
                Stroke::Key(Key::Tab),
                word("b%sc"),
                Stroke::Key(Key::Enter),
                word("d"),
                Stroke::Key(Key::Enter),
            ]
        );
        assert!(strokes_of("日本").is_err());
    }

    #[test]
    fn an_emulator_that_does_not_tell_its_name_is_still_listed() {
        let name = |serial: &str| match serial {
            "emulator-5554" => Err(unavailable("closed")),
            _ => Ok("Tablet\nOK\n".into()),
        };
        let devices = listing("", &running_in(TWO, name, |_| Ok(true)));
        let ids: Vec<_> = devices.iter().map(|device| device.id.as_str()).collect();
        assert_eq!(ids, ["emulator-5554", "Tablet"]);
    }
}
