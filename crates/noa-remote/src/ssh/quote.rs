use std::path::Path;
use std::process::Command;

use super::SshError;

pub(super) fn plain(path: &Path) -> Result<&str, SshError> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.contains(char::is_control))
        .ok_or_else(|| unusable(path, "it is not absolute UTF-8 without control characters"))
}

fn unusable(path: &Path, reason: &'static str) -> SshError {
    SshError::UnusablePath {
        path: path.to_owned(),
        reason,
    }
}

/// ssh_config(5), TOKENS and ENVIRONMENT VARIABLES: `%%` is a literal `%`, and
/// `${` has no escape.
pub(super) fn client_path(path: &Path) -> Result<String, SshError> {
    let text = plain(path)?;
    if text.contains("${") {
        return Err(unusable(path, "it has a `${`"));
    }
    Ok(percent(text))
}

/// sshd_config(5), AuthorizedKeysFile: the path is a glob(3) pattern with tokens.
pub(super) fn authorized_keys_path(path: &Path) -> Result<String, SshError> {
    let text = plain(path)?;
    if text.contains(['*', '?', '[', '\\']) {
        return Err(unusable(path, r"it has one of the wildcards * ? [ \"));
    }
    Ok(percent(text))
}

pub(super) fn percent(text: &str) -> String {
    text.replace('%', "%%")
}

/// ssh_config(5) and sshd_config(5): an argument in double quotes, where `\"`
/// and `\\` are the escapes.
pub(super) fn config_word(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', r"\\").replace('"', "\\\""))
}

/// ssh(1), `-L`: the fields are separated by `:`, and a backslash escapes.
pub(super) fn forward_field(text: &str) -> String {
    text.replace('\\', r"\\").replace(':', r"\:")
}

/// sshd runs a command with the user's login shell. A backslash stays outside the
/// single quotes, because fish takes it as an escape inside them.
pub(super) fn shell_word(text: &str) -> String {
    let quoted = text.replace('\\', "\0").replace('\'', r"'\''");
    format!("'{}'", quoted.replace('\0', r"'\\'"))
}

pub(super) fn proxy_command(command: &Command) -> String {
    let words: Vec<String> = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|word| shell_word(&word.to_string_lossy()))
        .collect();
    percent(&words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = r#"a b'c"d$HOME`id`%h%%\e\\f;g|h&*?~#!:"#;

    #[test]
    fn a_shell_word_comes_back_from_the_shell_unchanged() {
        for text in ["", "plain", "'", "\\", "'\\'", "\\'", "-n", HOSTILE] {
            let output = Command::new("/bin/sh")
                .args(["-c", &format!("printf %s {}", shell_word(text))])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(output.stdout).unwrap(), text);
        }
        assert_eq!(shell_word(r"it's a\b"), r"'it'\''s a'\\'b'");
    }

    #[test]
    fn a_proxy_command_quotes_for_the_shell_and_doubles_percent() {
        let mut command = Command::new("/usr/bin/ssh");
        command.args(["-S", "/a b/$x'%C", "noa-hub dial a"]);
        assert_eq!(
            proxy_command(&command),
            r"'/usr/bin/ssh' '-S' '/a b/$x'\''%%C' 'noa-hub dial a'"
        );
    }

    #[test]
    fn openssh_reads_back_a_quoted_word() {
        let path = format!("/{}", HOSTILE.replace('%', ""));
        let output = Command::new(super::super::SSH)
            .args(["-G", "-F", "none", "-o"])
            .arg(format!("UserKnownHostsFile={}", config_word(&path)))
            .arg("host")
            .output()
            .unwrap();
        let printed = String::from_utf8(output.stdout).unwrap();
        let expected = format!("userknownhostsfile {path}");
        assert!(printed.lines().any(|line| line == expected), "{printed}");
    }

    #[test]
    fn a_path_that_openssh_cannot_take_is_an_error() {
        for bad in ["relative", "/a\nb", "/a\0b", "/${HOME}/x"] {
            assert!(client_path(Path::new(bad)).is_err(), "{bad:?}");
        }
        assert_eq!(client_path(Path::new("/a $b/%h")).unwrap(), "/a $b/%%h");
    }

    #[test]
    fn a_keys_file_that_sshd_would_take_as_a_pattern_is_an_error() {
        for bad in ["relative", "/a*", "/a?", "/[a]", r"/a\b"] {
            assert!(authorized_keys_path(Path::new(bad)).is_err(), "{bad:?}");
        }
        assert_eq!(authorized_keys_path(Path::new("/a %")).unwrap(), "/a %%");
    }

    #[test]
    fn a_forward_field_escapes_its_separator() {
        assert_eq!(forward_field(r"/a:b\c"), r"/a\:b\\c");
    }
}
