use std::fmt;
use std::process::Command;
use std::str::FromStr;

use super::{SshError, output};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserName(String);

impl UserName {
    pub fn current() -> Result<Self, SshError> {
        output(Command::new("/usr/bin/id").arg("-un"), "")?
            .trim_end()
            .parse()
    }
}

impl FromStr for UserName {
    type Err = SshError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let valid = !text.is_empty()
            && !text.starts_with('-')
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte));
        valid
            .then(|| Self(text.to_owned()))
            .ok_or(SshError::InvalidUserName)
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_name_is_no_option_and_no_pattern() {
        for good in ["noa", "First.Last", "a_b-c", "_www", "9", "a+b"] {
            assert_eq!(good.parse::<UserName>().unwrap().to_string(), good);
        }
        for bad in ["", "-a", "a b", "a@b", "a*", "?", "!a", "a\n", "%h", "é"] {
            assert!(bad.parse::<UserName>().is_err(), "{bad:?}");
        }
    }
}
