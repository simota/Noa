use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

const MAX_NAME_LEN: usize = 32;
pub(crate) const KEY_TYPE: &str = "ssh-ed25519";
/// RFC 8709 §4: `string "ssh-ed25519"`, then `string key` of 32 bytes.
const KEY_BLOB_HEADER: &[u8] = b"\0\0\0\x0bssh-ed25519\0\0\0\x20";
const KEY_BLOB_LEN: usize = 51;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceName(String);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "a device name is 1 to 32 of a-z, 0-9 and '-', and starts and ends with a letter or a digit"
)]
pub struct InvalidDeviceName;

impl FromStr for DeviceName {
    type Err = InvalidDeviceName;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let alphanumeric = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let bytes = text.as_bytes();
        let valid = bytes.len() <= MAX_NAME_LEN
            && bytes.first().is_some_and(alphanumeric)
            && bytes.last().is_some_and(alphanumeric)
            && bytes.iter().all(|byte| alphanumeric(byte) || *byte == b'-');
        valid
            .then(|| Self(text.to_owned()))
            .ok_or(InvalidDeviceName)
    }
}

impl TryFrom<String> for DeviceName {
    type Error = InvalidDeviceName;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<DeviceName> for String {
    fn from(name: DeviceName) -> Self {
        name.0
    }
}

impl fmt::Display for DeviceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicKey {
    base64: String,
}

impl PublicKey {
    pub fn from_base64(base64: &str) -> Result<Self, InvalidPublicKey> {
        let blob = decode_unpadded_base64(base64).ok_or(InvalidPublicKey)?;
        if blob.len() != KEY_BLOB_LEN || !blob.starts_with(KEY_BLOB_HEADER) {
            return Err(InvalidPublicKey);
        }
        Ok(Self {
            base64: base64.to_owned(),
        })
    }

    pub(crate) fn base64(&self) -> &str {
        &self.base64
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("a device key is `ssh-ed25519 <base64>` of a 32-byte ed25519 public key")]
pub struct InvalidPublicKey;

impl FromStr for PublicKey {
    type Err = InvalidPublicKey;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let rest = text
            .strip_prefix(KEY_TYPE)
            .and_then(|rest| rest.strip_prefix(' '))
            .ok_or(InvalidPublicKey)?;
        let base64 = rest
            .split_once([' ', '\t'])
            .map_or(rest, |(base64, _comment)| base64);
        Self::from_base64(base64)
    }
}

impl PublicKey {
    pub(crate) fn blob(&self) -> Vec<u8> {
        decode_unpadded_base64(&self.base64).expect("a parsed key decodes")
    }
}

impl TryFrom<String> for PublicKey {
    type Error = InvalidPublicKey;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<PublicKey> for String {
    fn from(key: PublicKey) -> Self {
        key.to_string()
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{KEY_TYPE} {}", self.base64)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct UserName(String);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("a user name is made of a-z, A-Z, 0-9, '.', '_', '+' and '-', and does not start with '-'")]
pub struct InvalidUserName;

impl FromStr for UserName {
    type Err = InvalidUserName;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let valid = !text.is_empty()
            && !text.starts_with('-')
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte));
        valid.then(|| Self(text.to_owned())).ok_or(InvalidUserName)
    }
}

impl TryFrom<String> for UserName {
    type Error = InvalidUserName;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn decode_unpadded_base64(text: &str) -> Option<Vec<u8>> {
    let (groups, rest) = text.as_bytes().as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let mut decoded = Vec::with_capacity(text.len() / 4 * 3);
    for group in groups {
        let mut bits = 0u32;
        for &symbol in group {
            bits = bits << 6 | u32::from(base64_value(symbol)?);
        }
        decoded.extend_from_slice(&bits.to_be_bytes()[1..]);
    }
    Some(decoded)
}

fn base64_value(symbol: u8) -> Option<u8> {
    match symbol {
        b'A'..=b'Z' => Some(symbol - b'A'),
        b'a'..=b'z' => Some(symbol - b'a' + 26),
        b'0'..=b'9' => Some(symbol - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g";

    #[test]
    fn a_device_name_is_lowercase_alphanumeric_with_inner_hyphens() {
        for good in ["a", "7", "home-mini", "a--b", &"x".repeat(32)] {
            assert_eq!(good.parse::<DeviceName>().unwrap().to_string(), good);
        }
        for bad in [
            "",
            "-a",
            "a-",
            "-",
            "Home",
            "a b",
            "a/b",
            "..",
            "a.b",
            "a\n",
            "é",
            &"x".repeat(33),
        ] {
            assert_eq!(bad.parse::<DeviceName>(), Err(InvalidDeviceName), "{bad:?}");
        }
    }

    #[test]
    fn a_public_key_drops_its_comment() {
        for text in [
            KEY.to_owned(),
            format!("{KEY} me@home"),
            format!("{KEY}\ta b"),
        ] {
            assert_eq!(text.parse::<PublicKey>().unwrap().to_string(), KEY);
        }
    }

    #[test]
    fn a_public_key_is_a_whole_ed25519_blob() {
        let other_type = KEY.replacen("AAAAC3NzaC1lZDI1NTE5", "AAAAC3NzaC1lZDI1NTE6", 1);
        let other_key_length = KEY.replacen("AAAAI", "AAAAH", 1);
        for bad in [
            "",
            "ssh-ed25519",
            "ssh-ed25519 ",
            "ssh-rsa AAAAB3NzaC1yc2E=",
            &KEY[..KEY.len() - 1],
            &KEY[..KEY.len() - 4],
            &format!("{KEY}AAAA"),
            &format!("{KEY}="),
            &KEY.replacen(' ', "  ", 1),
            &format!(" {KEY}"),
            &KEY.replacen("AQID", "AQ-D", 1).replacen("AECA", "AE_A", 1),
            &other_type,
            &other_key_length,
        ] {
            assert_eq!(bad.parse::<PublicKey>(), Err(InvalidPublicKey), "{bad:?}");
        }
    }

    #[test]
    fn a_user_name_is_no_option_and_no_pattern() {
        for good in ["noa", "First.Last", "a_b-c", "_www", "9", "a+b"] {
            assert_eq!(good.parse::<UserName>().unwrap().to_string(), good);
        }
        for bad in ["", "-a", "a b", "a@b", "a*", "?", "!a", "a\n", "%h", "é"] {
            assert_eq!(bad.parse::<UserName>(), Err(InvalidUserName), "{bad:?}");
        }
    }

    #[test]
    fn deserializing_parses() {
        assert!(serde_json::from_str::<DeviceName>("\"../x\"").is_err());
        assert!(serde_json::from_str::<UserName>("\"-x\"").is_err());
        assert!(serde_json::from_str::<PublicKey>("\"ssh-ed25519 AAAA\"").is_err());
    }
}
