pub mod adb;
#[cfg(all(target_os = "macos", feature = "native"))]
mod bridge;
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
        self
    }
}

pub fn devices() -> Found {
    let mut found = Found::default();
    let listed = [
        (Platform::Ios, simctl::devices()),
        (Platform::Android, adb::devices()),
    ];
    for (platform, listed) in listed {
        match listed {
            Ok(devices) => found.devices.extend(devices),
            Err(error) => {
                found.missing.push(error.message);
                found.unlisted.push(platform);
            }
        }
    }
    found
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

pub fn choose(devices: &[Device], wanted: Option<&str>) -> Result<Device> {
    if let Some(named) = devices.iter().find(|device| Some(&*device.id) == wanted) {
        return Ok(named.clone());
    }
    let mut running = devices.iter().filter(|device| device.serial().is_some());
    if let Some(named) = running.find(|device| device.serial() == wanted) {
        return Ok(named.clone());
    }
    let fits = |device: &&Device| match wanted {
        Some(wanted) => device.name == wanted,
        None => device.power == Power::On,
    };
    let fitting: Vec<&Device> = devices.iter().filter(fits).collect();
    let running = |device: &&&Device| device.power == Power::On;
    let running: Vec<&&Device> = fitting.iter().filter(running).collect();
    match (&fitting[..], &running[..]) {
        ([only], _) => Ok((*only).clone()),
        (_, [only]) => Ok((**only).clone()),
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
}
