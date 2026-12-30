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
}

pub fn devices() -> Found {
    let mut found = Found::default();
    for listed in [simctl::devices(), adb::devices()] {
        match listed {
            Ok(devices) => found.devices.extend(devices),
            Err(error) => found.missing.push(error.message),
        }
    }
    found
}

impl Device {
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
}
