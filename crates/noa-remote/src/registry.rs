use std::fmt;
use std::path::Path;

use crate::device::{DeviceName, PublicKey};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: DeviceName,
    pub key: PublicKey,
}

#[derive(Debug, Default)]
pub struct Registry {
    devices: Vec<Device>,
}

impl Registry {
    pub fn parse(authorized_keys: &str) -> Self {
        let lines: Vec<Device> = authorized_keys
            .split('\n')
            .filter_map(device_line)
            .collect();
        let mut devices: Vec<Device> = Vec::new();
        for device in &lines {
            let ambiguous = lines
                .iter()
                .any(|other| other.name == device.name && other.key != device.key);
            if !ambiguous && !devices.contains(device) {
                devices.push(device.clone());
            }
        }
        Self { devices }
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    pub fn get(&self, name: &DeviceName) -> Option<&Device> {
        self.devices.iter().find(|device| device.name == *name)
    }
}

fn device_line(line: &str) -> Option<Device> {
    let (command, key) = line
        .strip_suffix('\r')
        .unwrap_or(line)
        .strip_prefix("restrict,command=\"")?
        .split_once("\" ")?;
    let (executable, device) = command.rsplit_once(" session --device ")?;
    let (name, session_key) = device.split_once(" --key ")?;
    let device = Device {
        name: name.parse().ok()?,
        key: key.parse().ok()?,
    };
    let ours = executable == "noa-hub" || QuotedExecutable::is_quoted(executable);
    (ours && session_key == device.key.base64()).then_some(device)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuotedExecutable(String);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "the path of noa-hub must be absolute UTF-8 without quotes, backslashes and control characters"
)]
pub struct UnquotableExecutable;

impl QuotedExecutable {
    pub fn new(path: &Path) -> Result<Self, UnquotableExecutable> {
        let text = path
            .to_str()
            .filter(|text| {
                text.starts_with('/')
                    && !text.contains(|c: char| c.is_control() || matches!(c, '\'' | '"' | '\\'))
            })
            .ok_or(UnquotableExecutable)?;
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-');
        Ok(Self(if text.chars().all(plain) {
            text.to_owned()
        } else {
            format!("'{text}'")
        }))
    }

    fn is_quoted(word: &str) -> bool {
        let path = word
            .strip_prefix('\'')
            .and_then(|word| word.strip_suffix('\''))
            .unwrap_or(word);
        Self::new(Path::new(path)).is_ok_and(|quoted| quoted.0 == word)
    }
}

impl fmt::Display for QuotedExecutable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Enrollment {
    Unchanged,
    Added(Vec<u8>),
    Replaced(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EnrollError {
    #[error("{0} is registered with another key; --replace puts the new key in its place")]
    NameTaken(DeviceName),
    #[error(
        "another line of ~/.ssh/authorized_keys has this key, and sshd obeys only the first one"
    )]
    KeyTaken,
}

pub fn enroll(
    authorized_keys: &[u8],
    device: &Device,
    executable: &QuotedExecutable,
    replace: bool,
) -> Result<Enrollment, EnrollError> {
    let mut lines = split_lines(authorized_keys);
    if lines
        .iter()
        .any(|line| has_key(line, &device.key) && device_in(line).as_ref() != Some(device))
    {
        return Err(EnrollError::KeyTaken);
    }
    let new = format!(
        "restrict,command=\"{executable} session --device {} --key {}\" {}",
        device.name,
        device.key.base64(),
        device.key
    );
    let named: Vec<Device> = lines
        .iter()
        .filter_map(|line| device_in(line))
        .filter(|found| found.name == device.name)
        .collect();
    if named.is_empty() {
        let after_the_last_line = match lines.last() {
            Some(&[]) => lines.len() - 1,
            _ => lines.len(),
        };
        lines.insert(after_the_last_line, new.as_bytes());
        return Ok(Enrollment::Added(lines.join(&b'\n')));
    }
    if named.iter().all(|found| found.key == device.key) {
        return Ok(Enrollment::Unchanged);
    }
    if !replace {
        return Err(EnrollError::NameTaken(device.name.clone()));
    }
    let mut new = Some(new.as_bytes());
    let lines: Vec<&[u8]> = lines
        .into_iter()
        .filter_map(|line| {
            if is_named(line, &device.name) {
                new.take()
            } else {
                Some(line)
            }
        })
        .collect();
    Ok(Enrollment::Replaced(lines.join(&b'\n')))
}

pub fn without_device(authorized_keys: &[u8], name: &DeviceName) -> Option<Vec<u8>> {
    let mut lines = split_lines(authorized_keys);
    let before = lines.len();
    lines.retain(|line| !is_named(line, name));
    (lines.len() < before).then(|| lines.join(&b'\n'))
}

fn split_lines(authorized_keys: &[u8]) -> Vec<&[u8]> {
    authorized_keys.split(|byte| *byte == b'\n').collect()
}

fn device_in(line: &[u8]) -> Option<Device> {
    device_line(&String::from_utf8_lossy(line))
}

fn is_named(line: &[u8], name: &DeviceName) -> bool {
    device_in(line).is_some_and(|device| device.name == *name)
}

fn has_key(line: &[u8], key: &PublicKey) -> bool {
    let key = key.base64().as_bytes();
    let first = line.iter().find(|byte| !matches!(byte, b' ' | b'\t'));
    first != Some(&b'#') && line.windows(key.len()).any(|part| part == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(last: char) -> String {
        format!(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}{last}",
            "A".repeat(42)
        )
    }

    fn line(name: &str, key: &str) -> String {
        let base64 = key.strip_prefix("ssh-ed25519 ").unwrap();
        format!("restrict,command=\"noa-hub session --device {name} --key {base64}\" {key}")
    }

    fn names(registry: &Registry) -> Vec<String> {
        registry
            .devices()
            .iter()
            .map(|device| device.name.to_string())
            .collect()
    }

    #[test]
    fn only_lines_of_the_exact_shape_are_devices() {
        let good = line("home-mini", &key('B'));
        let text = [
            "# a comment".to_owned(),
            String::new(),
            key('C'),
            format!("{} owner@laptop", key('D')),
            good.clone(),
            format!("{} office", line("office", &key('E'))),
            format!("#{}", line("off", &key('F'))),
            format!(" {}", line("indented", &key('F'))),
            good.replace("restrict,", ""),
            good.replace("restrict,", "restrict,pty,"),
            good.replace("noa-hub", "/usr/bin/noa-hub"),
            good.replace("home-mini", "home-mini; id"),
            good.replace("home-mini", "Home"),
            good.replace("ssh-ed25519", "ssh-rsa"),
            good.replace("\" ssh", "\",pty ssh"),
        ]
        .join("\n");
        let registry = Registry::parse(&text);
        assert_eq!(names(&registry), ["home-mini", "office"]);
        let office = registry.get(&"office".parse().unwrap()).unwrap();
        assert_eq!(office.key.to_string(), key('E'));
    }

    #[test]
    fn a_line_whose_two_keys_differ_or_that_names_one_is_no_device() {
        let good = line("home", &key('B'));
        assert_eq!(names(&Registry::parse(&good)), ["home"]);
        let (command, _) = good.split_once("\" ").unwrap();
        let (without_key, _) = command.split_once(" --key ").unwrap();
        for bad in [
            format!("{command}\" {}", key('C')),
            format!("{command} \" {}", key('B')),
            format!("{without_key}\" {}", key('B')),
            format!("{without_key} --key \" {}", key('B')),
        ] {
            assert_eq!(Registry::parse(&bad).devices(), [], "{bad}");
        }
    }

    #[test]
    fn a_name_with_two_keys_is_no_device() {
        let text = [
            line("a", &key('B')),
            line("b", &key('C')),
            line("a", &key('D')),
            line("b", &key('C')),
        ]
        .join("\n");
        assert_eq!(names(&Registry::parse(&text)), ["b"]);
    }

    fn device(name: &str, last: char) -> Device {
        Device {
            name: name.parse().unwrap(),
            key: key(last).parse().unwrap(),
        }
    }

    fn enroll_text(text: &str, device: &Device, replace: bool) -> Result<Enrollment, EnrollError> {
        let executable = QuotedExecutable::new(Path::new("/opt/noa-hub")).unwrap();
        enroll(text.as_bytes(), device, &executable, replace)
    }

    fn written(name: &str, last: char) -> String {
        line(name, &key(last)).replace("noa-hub", "/opt/noa-hub")
    }

    #[test]
    fn a_path_is_quoted_for_sh_or_refused() {
        let quoted = |path: &str| QuotedExecutable::new(Path::new(path)).map(|word| word.0);
        assert_eq!(quoted("/opt/noa-hub").unwrap(), "/opt/noa-hub");
        assert_eq!(quoted("/a b/$x;é").unwrap(), "'/a b/$x;é'");
        for bad in ["noa-hub", "", "/a'b", "/a\"b", "/a\\b", "/a\nb", "/a\tb"] {
            assert_eq!(quoted(bad), Err(UnquotableExecutable), "{bad:?}");
        }
    }

    #[test]
    fn only_a_quoted_absolute_path_makes_a_device() {
        let device = |executable: &str| {
            let line = line("home", &key('B')).replace("noa-hub", executable);
            names(&Registry::parse(&line)) == ["home"]
        };
        for good in [
            "/opt/noa-hub",
            "'/a b/noa-hub'",
            "'/a session --device b/x'",
        ] {
            assert!(device(good), "{good}");
        }
        for bad in [
            "./noa-hub",
            "/a b/noa-hub",
            "'/opt/noa-hub'",
            "id; /noa-hub",
            "'/a b",
        ] {
            assert!(!device(bad), "{bad}");
        }
    }

    #[test]
    fn enrolling_and_removing_keep_every_other_byte() {
        for text in ["", "a", "a\n", "a\n\n", "\r\n# b\r\n\n c", "\n"] {
            let home = device("home", 'B');
            let Ok(Enrollment::Added(added)) = enroll_text(text, &home, false) else {
                panic!("{text:?} was not extended");
            };
            assert!(added.starts_with(text.as_bytes()), "{text:?}");
            let registry = Registry::parse(std::str::from_utf8(&added).unwrap());
            assert_eq!(registry.devices(), std::slice::from_ref(&home));
            assert_eq!(
                without_device(&added, &home.name).unwrap(),
                text.as_bytes(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_replacement_stands_where_the_first_line_of_the_name_stood() {
        let text = format!(
            "first\n{}\nmiddle\n{}\nlast",
            written("home", 'B'),
            written("home", 'C')
        );
        assert_eq!(
            enroll_text(&text, &device("home", 'C'), false),
            Err(EnrollError::NameTaken("home".parse().unwrap()))
        );
        let replaced = format!("first\n{}\nmiddle\nlast", written("home", 'C'));
        assert_eq!(
            enroll_text(&text, &device("home", 'C'), true),
            Ok(Enrollment::Replaced(replaced.into_bytes()))
        );
    }

    #[test]
    fn a_key_that_sshd_finds_in_another_line_is_taken() {
        let home = device("home", 'B');
        let key = key('B');
        let twin = format!("{}\n{key}", written("home", 'B'));
        for taken in [
            key.clone(),
            format!(" \t{key} me@laptop"),
            key.replace(' ', "  "),
            format!("command=\"echo # a\",no-pty {key}"),
            written("office", 'B'),
            twin,
        ] {
            for replace in [false, true] {
                let result = enroll_text(&taken, &home, replace);
                assert_eq!(result, Err(EnrollError::KeyTaken), "{taken}");
            }
        }
        let comment = format!(" \t# {key}\n");
        assert!(matches!(
            enroll_text(&comment, &home, false),
            Ok(Enrollment::Added(_))
        ));
    }
}
