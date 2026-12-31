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
        let lines: Vec<Device> = authorized_keys.lines().filter_map(device_line).collect();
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
    let (name, key) = line
        .strip_prefix("restrict,command=\"noa-hub session --device ")?
        .split_once("\" ")?;
    Some(Device {
        name: name.parse().ok()?,
        key: key.parse().ok()?,
    })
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
        format!("restrict,command=\"noa-hub session --device {name}\" {key}")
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
}
