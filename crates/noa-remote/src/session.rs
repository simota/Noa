use std::ffi::OsString;
use std::fmt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

/// RFC 4648, section 5.
const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const HELLO: &str = "hello";
const WEB_PREVIEW: &str = "web-preview";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Hello,
    WebPreview(PathBuf),
}

impl Command {
    pub fn parse(text: &str) -> Option<Self> {
        if text == HELLO {
            return Some(Self::Hello);
        }
        let (WEB_PREVIEW, word) = text.split_once(' ')? else {
            return None;
        };
        let directory = decode(word).filter(|bytes| !bytes.contains(&0))?;
        let directory = PathBuf::from(OsString::from_vec(directory));
        directory
            .is_absolute()
            .then_some(Self::WebPreview(directory))
    }
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hello => f.write_str(HELLO),
            Self::WebPreview(directory) => {
                let word = encode(directory.as_os_str().as_bytes());
                write!(f, "{WEB_PREVIEW} {word}")
            }
        }
    }
}

fn encode(bytes: &[u8]) -> String {
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let mut group = [0; 4];
        group[1..=chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes(group);
        let symbols = [18, 12, 6, 0].map(|shift| BASE64URL[(bits >> shift) as usize & 63]);
        text.extend(symbols[..=chunk.len()].iter().copied().map(char::from));
    }
    text
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    for group in text.as_bytes().chunks(4) {
        let mut bits = 0;
        for (symbol, shift) in group.iter().zip([18, 12, 6, 0]) {
            let value = BASE64URL.iter().position(|known| known == symbol)?;
            bits |= (value as u32) << shift;
        }
        bytes.extend(&bits.to_be_bytes()[1..group.len()]);
    }
    (encode(&bytes) == text).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(directory: &[u8]) -> Command {
        Command::WebPreview(OsString::from_vec(directory.to_vec()).into())
    }

    #[test]
    fn each_directory_is_one_plain_word_and_comes_back_as_it_was() {
        assert_eq!(Command::Hello.to_string(), "hello");
        assert_eq!(preview(b"/a?>").to_string(), "web-preview L2E_Pg");
        for directory in [
            "/",
            "/a",
            "/ab",
            "/Users/me/src/noa",
            "/repo with spaces/日本語",
            "/a'b\"c;id $(id) `id`\\",
            "/two\nlines",
        ] {
            let command = preview(directory.as_bytes());
            let text = command.to_string();
            let word = text.strip_prefix("web-preview ").unwrap();
            let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
            assert!(word.bytes().all(is_plain), "{text}");
            assert_eq!(Command::parse(&text), Some(command));
        }
        let not_utf8 = preview(b"/\xff");
        assert_eq!(Command::parse(&not_utf8.to_string()), Some(not_utf8));
    }

    #[test]
    fn anything_else_is_no_command() {
        let word = |directory: &[u8]| preview(directory).to_string();
        let good = word(b"/ab");
        assert!(Command::parse(&good).is_some());
        for bad in [
            "",
            "Hello",
            "hello ",
            "hello\n",
            "hello;id",
            "web-preview",
            "web-preview ",
            "web-preview /ab",
            "web-preview 'L2Fi'",
            "web-preview \"L2Fi\"",
            "web-preview-control L2Fi",
            "web-preview L2F",
            "web-preview L",
            "web-preview L2E=",
            "web-preview L2F日",
            "web-preview L2E/Pg",
            &format!(" {good}"),
            &format!("{good}\n"),
            &format!("{good};id"),
            &format!("{good} L2Fi"),
            &format!("{good}\nhello"),
            &good.replace(' ', "  "),
            &good.replace(' ', "\t"),
            &word(b""),
            &word(b"relative/dir"),
            &word(b"/a\0b"),
        ] {
            assert_eq!(Command::parse(bad), None, "{bad:?}");
        }
    }
}
