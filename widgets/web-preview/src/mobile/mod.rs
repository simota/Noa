pub mod adb;
#[cfg(all(target_os = "macos", feature = "native"))]
mod bridge;
pub mod camera;
pub mod cli;
pub mod live;
pub mod phone;
pub mod program;
pub mod prompt;
pub mod shots;
pub mod simctl;
#[cfg(test)]
pub mod testkit;

use std::path::Path;
use std::time::Duration;

use crate::error::{Error, ErrorCode, Result};
use crate::model::Level;

pub use phone::{Button, Element, Key, Phone, Touch};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Ios,
    Android,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Power {
    Off,
    Starting,
    On,
    Ending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Handle {
    Simulator { data: std::path::PathBuf },
    Emulator { serial: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub os: String,
    pub platform: Platform,
    pub power: Power,
    #[serde(skip)]
    pub handle: Handle,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct App {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct LogEntry {
    pub at: String,
    pub level: Level,
    pub process: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogQuery {
    pub last: Duration,
    pub min_level: Level,
    pub app: Option<String>,
}

pub(crate) fn unavailable(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::Unavailable, message)
}

#[derive(Debug, Default)]
pub struct Found {
    pub devices: Vec<Device>,
    pub missing: Vec<String>,
    pub unlisted: Vec<Platform>,
    pub silent: Vec<String>,
}

impl Found {
    pub fn after(mut self, before: Option<&Found>) -> Found {
        let before = before.map_or(&[][..], |before| &before.devices);
        let unlisted = std::mem::take(&mut self.unlisted);
        let kept = before.iter().filter(|was| unlisted.contains(&was.platform));
        self.devices.extend(kept.cloned());
        for was in before {
            let Some(serial) = was.serial().filter(|serial| was.name != *serial) else {
                continue;
            };
            let is_unnamed =
                |device: &Device| device.serial() == Some(serial) && device.name == serial;
            if let Some(at) = self.devices.iter().position(is_unnamed) {
                self.devices[at] = was.clone();
                self.devices.retain(|device| {
                    device.platform != was.platform
                        || device.serial().is_some()
                        || device.name != was.name
                });
            }
        }
        let silent = std::mem::take(&mut self.silent);
        for device in &mut self.devices {
            let is_silent = |serial| silent.iter().any(|silent| silent == serial);
            let was = before
                .iter()
                .find(|was| was.instance() == device.instance());
            if let (Some(was), Some(true)) = (was, device.serial().map(is_silent)) {
                device.power = was.power;
            }
        }
        tell_apart(&mut self.devices);
        self
    }

    pub fn choose(&self, wanted: Option<&str>) -> Result<Device> {
        let chosen = choose(&self.devices, wanted);
        let is_unsure = !self.unlisted.is_empty() || !self.silent.is_empty();
        if chosen.is_ok() && wanted.is_none() && is_unsure {
            let unread: Vec<&str> = self
                .missing
                .iter()
                .chain(&self.silent)
                .map(String::as_str)
                .collect();
            return Err(Error::new(
                ErrorCode::Conflict,
                format!(
                    "状態を読めないデバイスがあるため、1 つに決められません。--device に ID を指定してください（{}）",
                    unread.join(" / ")
                ),
            ));
        }
        chosen.map_err(|error| {
            if self.missing.is_empty() || error.code != ErrorCode::NotFound {
                return error;
            }
            let missing = self.missing.join(" / ");
            Error::new(error.code, format!("{}（{missing}）", error.message))
        })
    }
}

pub fn devices() -> Found {
    let mut found = Found::default();
    let simulators = simctl::devices().map(|devices| Found {
        devices,
        ..Found::default()
    });
    let listed = [
        (Platform::Ios, simulators),
        (Platform::Android, adb::devices()),
    ];
    for (platform, listed) in listed {
        match listed {
            Ok(listed) => {
                found.devices.extend(listed.devices);
                found.silent.extend(listed.silent);
            }
            Err(error) => {
                found.missing.push(error.message);
                let is_installed = match platform {
                    Platform::Ios => simctl::is_installed(),
                    Platform::Android => adb::is_installed(),
                };
                if is_installed {
                    found.unlisted.push(platform);
                }
            }
        }
    }
    found
}

fn tell_apart(devices: &mut [Device]) {
    let running = devices.iter().filter(|device| device.serial().is_some());
    let names: Vec<String> = running.map(|device| device.name.clone()).collect();
    for device in &mut *devices {
        let Some(serial) = device.serial() else {
            continue;
        };
        let namesakes = names.iter().filter(|name| **name == device.name);
        device.id = match namesakes.count() {
            1 => device.name.clone(),
            _ => serial.to_owned(),
        };
    }
    let ids: Vec<String> = devices.iter().map(|device| device.id.clone()).collect();
    for device in devices {
        let is_shared = ids.iter().filter(|id| **id == device.id).count() > 1;
        if is_shared && device.serial().is_some() {
            device.id = device.instance();
        }
    }
}

impl Device {
    fn serial(&self) -> Option<&str> {
        match &self.handle {
            Handle::Emulator { serial } => serial.as_deref(),
            Handle::Simulator { .. } => None,
        }
    }

    pub fn instance(&self) -> String {
        match self.serial() {
            Some(serial) => format!("{}@{serial}", self.name),
            None => self.id.clone(),
        }
    }

    pub fn is_still(&self, instance: &str) -> bool {
        let name = instance.split_once('@').map_or(instance, |(name, _)| name);
        let has_ended = self.serial().is_none();
        let had_not_started = name == instance;
        let is_the_avd = self.platform == Platform::Android && self.name == name;
        self.instance() == instance || (is_the_avd && (has_ended || had_not_started))
    }

    pub fn boot(&self) -> Result<()> {
        match self.platform {
            Platform::Ios => simctl::boot(self),
            Platform::Android => adb::boot(self),
        }
    }

    pub fn shut_down(&self) -> Result<()> {
        match self.platform {
            Platform::Ios => simctl::shut_down(self),
            Platform::Android => adb::shut_down(self),
        }
    }

    pub fn connect(&self) -> Result<Box<dyn Phone>> {
        self.needs_power()?;
        match self.platform {
            Platform::Ios => simctl::connect(self),
            Platform::Android => adb::connect(self),
        }
    }

    pub fn install(&self, package: &Path) -> Result<()> {
        self.needs_power()?;
        match self.platform {
            Platform::Ios => simctl::install(self, package),
            Platform::Android => adb::install(self, package),
        }
    }

    pub fn apps(&self) -> Result<Vec<App>> {
        self.needs_power()?;
        match self.platform {
            Platform::Ios => simctl::apps(self),
            Platform::Android => adb::apps(self),
        }
    }

    pub fn launch(&self, app: &str) -> Result<()> {
        self.needs_power()?;
        check_app_id(app)?;
        match self.platform {
            Platform::Ios => simctl::launch(self, app),
            Platform::Android => adb::launch(self, app),
        }
    }

    pub fn terminate(&self, app: &str) -> Result<()> {
        self.needs_power()?;
        check_app_id(app)?;
        match self.platform {
            Platform::Ios => simctl::terminate(self, app),
            Platform::Android => adb::terminate(self, app),
        }
    }

    pub fn open_url(&self, url: &str) -> Result<()> {
        self.needs_power()?;
        match self.platform {
            Platform::Ios => simctl::open_url(self, url),
            Platform::Android => adb::open_url(self, url),
        }
    }

    pub fn logs(&self, query: &LogQuery) -> Result<Vec<LogEntry>> {
        self.needs_power()?;
        if let Some(app) = &query.app {
            check_app_id(app)?;
        }
        match self.platform {
            Platform::Ios => simctl::logs(self, query),
            Platform::Android => adb::logs(self, query),
        }
    }

    pub fn printed(&self, app: &str) -> Result<Option<String>> {
        check_app_id(app)?;
        match &self.handle {
            Handle::Simulator { data } => simctl::printed(data, app),
            Handle::Emulator { .. } => Ok(None),
        }
    }

    fn needs_power(&self) -> Result<()> {
        match self.power {
            Power::On => Ok(()),
            Power::Starting => Err(Error::new(
                ErrorCode::Conflict,
                format!("{} は起動中です", self.name),
            )),
            Power::Ending => Err(Error::new(
                ErrorCode::Conflict,
                format!("{} は終了処理中です", self.name),
            )),
            Power::Off => Err(Error::new(
                ErrorCode::Conflict,
                format!("{} は起動していません", self.name),
            )),
        }
    }
}

fn check_app_id(app: &str) -> Result<()> {
    let is_one = !app.is_empty()
        && !app.starts_with(['-', '.'])
        && app
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte));
    if is_one {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::InvalidRequest,
        format!("アプリは com.example.app の形の ID で指定してください: {app}"),
    ))
}

fn choose(devices: &[Device], wanted: Option<&str>) -> Result<Device> {
    let mut running = devices.iter().filter(|device| device.serial().is_some());
    if let Some(named) = running.find(|device| device.serial() == wanted) {
        return Ok(named.clone());
    }
    let is_named = |device: &&Device| {
        let instance = device.instance();
        [instance.as_str(), &device.id].map(Some).contains(&wanted)
    };
    if let Some(named) = devices.iter().find(is_named) {
        return Ok(named.clone());
    }
    let fits = |device: &&Device| match wanted {
        Some(wanted) => device.name == wanted,
        None => device.power == Power::On,
    };
    let fitting: Vec<&Device> = devices.iter().filter(fits).collect();
    let awake = fitting.iter().filter(|device| device.power != Power::Off);
    let awake: Vec<&&Device> = awake.collect();
    match (&fitting[..], &awake[..]) {
        ([only], _) => Ok((*only).clone()),
        (_, [only]) if only.power == Power::On => Ok((**only).clone()),
        ([], _) => Err(Error::new(
            ErrorCode::NotFound,
            match wanted {
                Some(wanted) => format!("デバイスがありません: {wanted}"),
                None => {
                    "起動しているデバイスがありません。devices で確かめ、boot で起動してください"
                        .into()
                }
            },
        )),
        (several, _) => {
            let ids: Vec<&str> = several.iter().map(|device| device.id.as_str()).collect();
            Err(Error::new(
                ErrorCode::Conflict,
                format!(
                    "デバイスが 1 つに決まりません。--device に ID を指定してください: {}",
                    ids.join("、")
                ),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::device;
    use super::*;

    #[test]
    fn the_only_running_device_is_chosen_without_a_name() {
        let devices = [
            device("a", "iPhone 17", Power::Off),
            device("b", "iPhone 17 Pro", Power::On),
        ];
        assert_eq!(choose(&devices, None).unwrap().id, "b");
        assert_eq!(
            choose(&devices[..1], None).unwrap_err().code,
            ErrorCode::NotFound
        );
        let both = [
            device("a", "iPhone 17", Power::On),
            device("b", "iPhone 17 Pro", Power::On),
        ];
        assert_eq!(choose(&both, None).unwrap_err().code, ErrorCode::Conflict);
    }

    #[test]
    fn a_name_that_several_runtimes_share_means_the_running_one() {
        let mut devices = [
            device("a", "iPhone 17", Power::Off),
            device("b", "iPhone 17", Power::Off),
        ];
        let error = choose(&devices, Some("iPhone 17")).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("a、b"), "{error}");
        assert_eq!(choose(&devices, Some("b")).unwrap().id, "b");
        devices[1].power = Power::On;
        assert_eq!(choose(&devices, Some("iPhone 17")).unwrap().id, "b");
        assert_eq!(
            choose(&devices, Some("Pixel")).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn an_app_id_is_neither_a_path_nor_shell_nor_an_option() {
        for good in ["com.example.app", "com.example.my-app_2"] {
            assert!(check_app_id(good).is_ok(), "{good}");
        }
        for bad in [
            "", "../x", "a/b", "a;reboot", "$(id)", "-n", ".hidden", "a b",
        ] {
            assert_eq!(
                check_app_id(bad).unwrap_err().code,
                ErrorCode::InvalidRequest,
                "{bad}"
            );
        }
    }

    #[test]
    fn a_device_that_is_off_takes_no_command() {
        let off = device("a", "iPhone 17", Power::Off);
        assert_eq!(
            off.launch("com.example.app").unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(off.connect().err().unwrap().code, ErrorCode::Conflict);
    }

    #[test]
    fn an_id_names_its_device_even_when_a_running_one_is_called_the_same() {
        let devices = [
            device("Pixel", "Pixel", Power::Off),
            device("b", "Pixel", Power::On),
        ];
        assert_eq!(choose(&devices, Some("Pixel")).unwrap().id, "Pixel");
    }

    fn emulator(id: &str, serial: &str) -> Device {
        Device {
            platform: Platform::Android,
            handle: Handle::Emulator {
                serial: Some(serial.into()),
            },
            ..device(id, "Pixel_9", Power::On)
        }
    }

    #[test]
    fn an_emulator_answers_to_its_serial_however_many_run() {
        let devices = [emulator("Pixel_9", "emulator-5556")];
        let chosen = choose(&devices, Some("emulator-5556"));
        assert_eq!(chosen.unwrap().id, "Pixel_9");
    }

    #[test]
    fn a_platform_that_could_not_be_listed_keeps_its_devices() {
        let before = Found {
            devices: vec![
                device("a", "iPhone 17", Power::On),
                emulator("Pixel_9", "e"),
            ],
            ..Found::default()
        };
        let now = Found {
            devices: vec![device("a", "iPhone 17", Power::Off)],
            missing: vec!["adb".into()],
            unlisted: vec![Platform::Android],
            ..Found::default()
        };
        let told: Vec<_> = now.after(Some(&before)).devices;
        let told: Vec<_> = told.iter().map(|d| (d.id.as_str(), d.power)).collect();
        assert_eq!(told, [("a", Power::Off), ("Pixel_9", Power::On)]);
    }

    #[test]
    fn an_emulator_that_does_not_tell_its_name_is_the_one_it_was() {
        let before = Found {
            devices: vec![emulator("Pixel_9", "emulator-5554")],
            ..Found::default()
        };
        let mut unnamed = emulator("emulator-5554", "emulator-5554");
        unnamed.name = "emulator-5554".into();
        let mut off = emulator("Pixel_9", "");
        off.power = Power::Off;
        off.handle = Handle::Emulator { serial: None };
        let now = Found {
            devices: vec![off, unnamed],
            ..Found::default()
        };
        assert_eq!(now.after(Some(&before)).devices, before.devices);
    }

    #[test]
    fn no_device_is_taken_unasked_while_others_could_not_be_listed() {
        let found = Found {
            devices: vec![device("a", "iPhone 17", Power::On)],
            missing: vec!["adb が失敗しました".into()],
            unlisted: vec![Platform::Android],
            ..Found::default()
        };
        let error = found.choose(None).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("adb が失敗しました"), "{error}");
        assert_eq!(found.choose(Some("a")).unwrap().id, "a");
        let without_an_sdk = Found {
            unlisted: Vec::new(),
            ..found
        };
        assert_eq!(without_an_sdk.choose(None).unwrap().id, "a");
    }

    #[test]
    fn a_name_that_two_emulators_share_means_neither() {
        let mut devices = [
            emulator("emulator-5554", "emulator-5554"),
            emulator("emulator-5556", "emulator-5556"),
        ];
        devices[1].power = Power::Starting;
        let error = choose(&devices, Some("Pixel_9")).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(choose(&devices, None).unwrap().id, "emulator-5554");
    }

    #[test]
    fn a_serial_is_no_name_of_another_emulator() {
        let mut misleading = emulator("emulator-5554", "emulator-5556");
        misleading.name = "emulator-5554".into();
        let devices = [misleading, emulator("Pixel_9", "emulator-5554")];
        let chosen = |wanted| choose(&devices, Some(wanted)).unwrap().id;
        assert_eq!(chosen("emulator-5554"), "Pixel_9");
        assert_eq!(chosen("emulator-5556"), "emulator-5554");
    }

    #[test]
    fn an_emulator_known_from_before_keeps_no_id_that_another_has() {
        let before = Found {
            devices: vec![emulator("Pixel_9", "emulator-5554")],
            ..Found::default()
        };
        let mut unnamed = emulator("emulator-5554", "emulator-5554");
        unnamed.name = "emulator-5554".into();
        let now = Found {
            devices: vec![unnamed, emulator("Pixel_9", "emulator-5556")],
            ..Found::default()
        };
        let devices = now.after(Some(&before)).devices;
        let ids: Vec<_> = devices.iter().map(|device| device.id.as_str()).collect();
        assert_eq!(ids, ["emulator-5554", "emulator-5556"]);
    }

    #[test]
    fn no_two_devices_share_an_id_whatever_an_avd_is_called() {
        let mut misleading = emulator("emulator-5554", "emulator-5558");
        misleading.name = "emulator-5554".into();
        let mut off = misleading.clone();
        off.power = Power::Off;
        off.handle = Handle::Emulator { serial: None };
        for confusing in [misleading, off] {
            let found = Found {
                devices: vec![
                    emulator("Pixel_9", "emulator-5554"),
                    emulator("Pixel_9", "emulator-5556"),
                    confusing,
                ],
                ..Found::default()
            };
            let devices = found.after(None).devices;
            let ids: std::collections::BTreeSet<_> = devices.iter().map(|d| &d.id).collect();
            assert_eq!(ids.len(), 3, "{ids:?}");
            for device in &devices[..2] {
                assert_eq!(choose(&devices, Some(&device.id)).unwrap(), *device);
            }
        }
    }

    #[test]
    fn an_emulator_is_named_together_with_its_serial() {
        let devices = [
            emulator("Pixel_9", "emulator-5554"),
            emulator("Tablet", "emulator-5556"),
        ];
        let named = devices[0].instance();
        assert_eq!(choose(&devices, Some(&named)).unwrap(), devices[0]);
        let gone = choose(&devices[1..], Some(&named)).unwrap_err();
        assert_eq!(gone.code, ErrorCode::NotFound);
    }
}
