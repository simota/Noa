use std::fmt;
use std::net::Ipv6Addr;

const MAX_REMOTE_NAME_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHub {
    user: Option<String>,
    host: String,
    port: Option<u16>,
}

impl RemoteHub {
    pub fn parse(value: &str) -> Option<Self> {
        let (user, address) = match value.split_once('@') {
            Some((user, address)) => (Some(user), address),
            None => (None, value),
        };
        let (host, port) = match address.strip_prefix('[') {
            Some(bracketed) => {
                let (host, rest) = bracketed.split_once(']')?;
                host.parse::<Ipv6Addr>().ok()?;
                let port = match rest {
                    "" => None,
                    _ => Some(rest.strip_prefix(':')?),
                };
                (host, port)
            }
            None => {
                let (host, port) = match address.split_once(':') {
                    Some((host, port)) => (host, Some(port)),
                    None => (address, None),
                };
                if !is_host_name(host) {
                    return None;
                }
                (host, port)
            }
        };
        if !user.is_none_or(is_user_name) {
            return None;
        }
        let port = match port {
            Some(port) => Some(parse_port(port)?),
            None => None,
        };
        Some(Self {
            user: user.map(str::to_string),
            host: host.to_string(),
            port,
        })
    }

    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }
}

impl fmt::Display for RemoteHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        if self.host.contains(':') {
            write!(f, "[{}]", self.host)?;
        } else {
            f.write_str(&self.host)?;
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteName(String);

impl RemoteName {
    pub fn parse(value: &str) -> Option<Self> {
        let alphanumeric = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let bytes = value.as_bytes();
        let valid = bytes.len() <= MAX_REMOTE_NAME_LEN
            && bytes.first().is_some_and(alphanumeric)
            && bytes.last().is_some_and(alphanumeric)
            && bytes.iter().all(|byte| alphanumeric(byte) || *byte == b'-');
        valid.then(|| Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RemoteName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_host_name(value: &str) -> bool {
    starts_as_word(value)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn is_user_name(value: &str) -> bool {
    starts_as_word(value)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
}

fn starts_as_word(value: &str) -> bool {
    value
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn parse_port(value: &str) -> Option<u16> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|port| *port != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_hub_reads_each_accepted_form_and_prints_it_back() {
        for (value, user, host, port) in [
            ("hub.example", None, "hub.example", None),
            ("hub", None, "hub", None),
            ("192.0.2.1:22", None, "192.0.2.1", Some(22)),
            ("noa@hub.example", Some("noa"), "hub.example", None),
            ("noa@hub.example:443", Some("noa"), "hub.example", Some(443)),
            ("noa@[2001:db8::1]:22", Some("noa"), "2001:db8::1", Some(22)),
            ("[2001:db8::1]", None, "2001:db8::1", None),
            (
                "noa-admin_1.x+y@my_hub-2:65535",
                Some("noa-admin_1.x+y"),
                "my_hub-2",
                Some(65535),
            ),
            ("hub:1", None, "hub", Some(1)),
        ] {
            let hub = RemoteHub::parse(value).unwrap_or_else(|| panic!("{value} is refused"));
            assert_eq!((hub.user(), hub.host(), hub.port()), (user, host, port));
            assert_eq!(hub.to_string(), value);
        }
    }

    #[test]
    fn remote_hub_refuses_options_and_whitespace_and_control_characters() {
        for value in [
            "",
            "  ",
            "-oProxyCommand=x",
            "-hub",
            "-l@hub",
            "noa@-oProxyCommand=x",
            "a b",
            " hub",
            "hub\t",
            "hub\nother",
            "hub\0",
            "hub\u{7f}",
            "hub\u{3000}",
            "no a@hub",
        ] {
            assert_eq!(RemoteHub::parse(value), None, "{value:?}");
        }
    }

    #[test]
    fn remote_hub_refuses_shell_metacharacters_in_every_part() {
        for meta in "|&;<>()$`\\\"'*?[]#~=%!{}^,/".chars() {
            for value in [
                format!("h{meta}id"),
                format!("n{meta}a@hub"),
                format!("hub:2{meta}2"),
                format!("[::1{meta}]:22"),
                format!("[::1]{meta}22"),
            ] {
                assert_eq!(RemoteHub::parse(&value), None, "{value:?}");
            }
        }
    }

    #[test]
    fn remote_hub_refuses_bad_ports_and_malformed_addresses() {
        for value in [
            "h:0",
            "h:70000",
            "h:65536",
            "h:",
            "h:+22",
            "h:-1",
            "h:ssh",
            "h:22:22",
            "[::1]:0",
            "[::1]:70000",
            "[::1]:",
            "[::1]22",
            "[::1",
            "[]",
            "[hub.example]:22",
            "[fe80::1%en0]",
            "2001:db8::1",
            "::1",
            "@hub",
            "noa@",
            "noa@:22",
            "a@b@hub",
            "..",
        ] {
            assert_eq!(RemoteHub::parse(value), None, "{value:?}");
        }
    }

    #[test]
    fn remote_name_is_one_to_32_lowercase_alphanumerics_and_inner_hyphens() {
        let longest = "a".repeat(MAX_REMOTE_NAME_LEN);
        for value in ["a", "7", "home-mini", "a--b", "0-9", &longest] {
            let name = RemoteName::parse(value).unwrap_or_else(|| panic!("{value} is refused"));
            assert_eq!(name.as_str(), value);
            assert_eq!(name.to_string(), value);
        }
        let too_long = "a".repeat(MAX_REMOTE_NAME_LEN + 1);
        for value in [
            "", "-", "-a", "a-", "Home", "a b", "a_b", "a.b", "a;b", "a\n", "é", &too_long,
        ] {
            assert_eq!(RemoteName::parse(value), None, "{value:?}");
        }
    }
}
