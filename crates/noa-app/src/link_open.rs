//! Opens a hyperlink/URL target via the macOS `open` command, gated by a
//! scheme allowlist. OSC 8 hyperlink URIs are untrusted terminal output (any
//! program running in the shell can set one), so only a small set of
//! obviously-safe schemes is ever handed to `open`.

use std::num::NonZeroU16;

use noa_ipc::HostFile;
use noa_remote::device::DeviceName;

/// The Cmd+click open target the hover-link machinery resolved: an OSC 8 /
/// auto-detected URI (dispatched through the scheme allowlist below), the
/// local path of an OSC 8 `file://` link, or a filesystem path already
/// resolved by the asynchronous hover probe.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LinkTarget {
    Uri(String),
    FileUri(std::path::PathBuf),
    Path {
        path: std::path::PathBuf,
        line: Option<u32>,
        column: Option<u32>,
    },
    OnDevice(DeviceName, LoopbackUrl),
    HostFile(HostFileLink),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct HostFileLink {
    pub path: String,
    pub confirmed: Option<HostFile>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

pub(crate) fn uri_target(uri: &str, mirrored_from: Option<DeviceName>) -> LinkTarget {
    let Some(device) = mirrored_from else {
        return LinkTarget::Uri(uri.to_owned());
    };
    if uri.starts_with("file://") {
        let path = noa_grid::file_uri_path_on(uri, &device.to_string());
        return LinkTarget::HostFile(HostFileLink {
            path: path.unwrap_or_else(|| uri.to_owned()),
            confirmed: None,
            line: None,
            column: None,
        });
    }
    match LoopbackUrl::parse(uri) {
        Some(url) => LinkTarget::OnDevice(device, url),
        None => LinkTarget::Uri(uri.to_owned()),
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LoopbackUrl {
    scheme: String,
    host: String,
    written_port: String,
    port: NonZeroU16,
    rest: String,
}

impl LoopbackUrl {
    fn parse(uri: &str) -> Option<Self> {
        let (scheme, after_scheme) = uri.split_once("://")?;
        let default_port = match scheme.to_ascii_lowercase().as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let end = after_scheme.find(['/', '?', '#']);
        let (authority, rest) = after_scheme.split_at(end.unwrap_or(after_scheme.len()));
        let host_length = match authority.strip_prefix("[::1]") {
            Some(after_host) => authority.len() - after_host.len(),
            None => authority.find(':').unwrap_or(authority.len()),
        };
        let (host, written_port) = authority.split_at(host_length);
        let is_loopback = ["localhost", "127.0.0.1", "[::1]", "0.0.0.0"]
            .iter()
            .any(|loopback| host.eq_ignore_ascii_case(loopback));
        if !is_loopback {
            return None;
        }
        let port = match written_port {
            "" | ":" => NonZeroU16::new(default_port)?,
            _ => {
                let digits = written_port.strip_prefix(':')?;
                let is_number = digits.bytes().all(|byte| byte.is_ascii_digit());
                digits.parse().ok().filter(|_| is_number)?
            }
        };
        Some(Self {
            scheme: scheme.to_owned(),
            host: host.to_owned(),
            written_port: written_port.to_owned(),
            port,
            rest: rest.to_owned(),
        })
    }

    pub(crate) fn port(&self) -> NonZeroU16 {
        self.port
    }

    pub(crate) fn through(&self, local_port: u16) -> String {
        let Self {
            scheme, host, rest, ..
        } = self;
        let host = match host.as_str() {
            "0.0.0.0" => "localhost",
            host => host,
        };
        let port = if local_port == self.port.get() {
            self.written_port.clone()
        } else {
            format!(":{local_port}")
        };
        format!("{scheme}://{host}{port}{rest}")
    }
}

const ALLOWED_SCHEMES: [&str; 3] = ["http", "https", "mailto"];

/// Pure and testable: does `uri` start with an allowed scheme (`scheme:`)?
/// Scheme matching is case-insensitive per RFC 3986; the rest of the URI is
/// untouched.
pub fn is_allowed_uri(uri: &str) -> bool {
    ALLOWED_SCHEMES.iter().any(|scheme| {
        uri.len() > scheme.len()
            && uri.as_bytes()[scheme.len()] == b':'
            && uri[..scheme.len()].eq_ignore_ascii_case(scheme)
    })
}

/// The desktop's "open with the default application" command: `open` on
/// macOS, `xdg-open` on freedesktop systems (Ghostty uses the same pair).
/// Never run a bare `open` off macOS — on Debian/Ubuntu it is `openvt`.
#[cfg(target_os = "macos")]
pub(crate) const SYSTEM_OPEN_COMMAND: &str = "open";
#[cfg(not(target_os = "macos"))]
pub(crate) const SYSTEM_OPEN_COMMAND: &str = "xdg-open";

/// Open `uri` in the user's default handler for it, if its scheme is
/// allowed. Silently refuses (with a log warning) otherwise — this is a
/// best-effort UI action, not a boundary that should ever panic.
pub fn open_uri(uri: &str) {
    // Wait on a detached thread, mirroring `open_path`: a dropped `Child` is
    // never reaped by std, so a fire-and-forget `spawn()` here left one
    // zombie per opened link for the life of the process (B06, 2026-09
    // audit). `open` returns as soon as the handler is launched, so the
    // thread is short-lived; the main thread must not block on it.
    let uri = uri.to_owned();
    std::thread::spawn(move || open_uri_blocking(&uri));
}

pub(crate) fn open_uri_blocking(uri: &str) {
    if !is_allowed_uri(uri) {
        log::warn!("refusing to open hyperlink with disallowed scheme: {uri}");
        return;
    }
    match std::process::Command::new(SYSTEM_OPEN_COMMAND)
        .arg(uri)
        .status()
    {
        Ok(status) if !status.success() => {
            log::warn!("`{SYSTEM_OPEN_COMMAND}` failed for hyperlink {uri} ({status})");
        }
        Ok(_) => {}
        Err(err) => log::warn!("failed to open hyperlink {uri}: {err}"),
    }
}

/// Open `path` (already resolved to an absolute filesystem path) in the
/// configured editor or with the macOS `open` command. The path is on-screen
/// text, which terminal output (or a file the user is viewing) controls just
/// like OSC 8 metadata, so the `open` fallback refuses anything it would run
/// rather than show — the same rule as [`open_file_uri`]. The check stats
/// the path on the opener thread, never the main thread, since a metadata
/// query on a wedged network volume can block.
pub fn open_path(
    path: &std::path::Path,
    line: Option<u32>,
    column: Option<u32>,
    editor: noa_config::FileLinkEditor,
) {
    let path = path.to_owned();
    std::thread::spawn(move || {
        if let Err(reason) = open_path_blocking(&path, line, column, editor) {
            log::warn!("not opening path {}: {reason}", path.display());
        }
    });
}

/// Open the local path of an OSC 8 `file://` hyperlink (Ghostty opens these
/// too). Unlike an on-screen path, the target is hidden behind arbitrary
/// link text, so anything `open` would *run* rather than show — an
/// executable, a `.command` script, an app bundle — is refused. The check
/// stats the path, so it runs on the opener thread like [`open_path`]'s.
pub fn open_file_uri(path: std::path::PathBuf, editor: noa_config::FileLinkEditor) {
    std::thread::spawn(move || {
        let opened = openable_file_link(&path)
            .and_then(|resolved| open_path_blocking(&resolved, None, None, editor));
        if let Err(reason) = opened {
            log::warn!("not opening file link {}: {reason}", path.display());
        }
    });
}

/// Extensions macOS `open` or `xdg-open` executes, installs, or follows
/// instead of displaying (bundles are directories, so this applies to both
/// kinds). Files with an execute bit are refused separately.
const LAUNCHABLE_EXTENSIONS: [&str; 26] = [
    "app",
    "command",
    "tool",
    "terminal",
    "workflow",
    "action",
    "scpt",
    "scptd",
    "applescript",
    "pkg",
    "mpkg",
    "prefpane",
    "saver",
    "webloc",
    "inetloc",
    "fileloc",
    "url",
    "jar",
    "desktop",
    "appimage",
    "flatpakref",
    "snap",
    "deb",
    "rpm",
    "run",
    "sh",
];

/// The resolved target of a `file://` link, or why it must not be opened.
/// Judges (and returns, for opening) the resolved path: a symlink without an
/// extension can point at an `.app`, and `open` follows it.
pub(crate) fn openable_file_link(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let resolved = std::fs::canonicalize(path).map_err(|err| err.to_string())?;
    let metadata = std::fs::metadata(&resolved).map_err(|err| err.to_string())?;
    if launches_when_opened(path, &metadata) || launches_when_opened(&resolved, &metadata) {
        return Err("it would launch rather than open".to_owned());
    }
    // `canonicalize` does not see through a Finder alias, but `open` does —
    // to whatever it references, an app included. Refuse aliases outright.
    if metadata.is_file() && is_finder_alias(&resolved) {
        return Err("it is a Finder alias".to_owned());
    }
    Ok(resolved)
}

/// A Finder alias: the `kIsAlias` Finder flag, or bookmark-alias data
/// (`book\0\0\0\0mark`) for an alias that lost its Finder info.
fn is_finder_alias(path: &std::path::Path) -> bool {
    use std::io::Read;

    let mut magic = [0u8; 12];
    has_finder_alias_flag(path)
        || std::fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut magic))
            .is_ok_and(|()| &magic == b"book\0\0\0\0mark")
}

/// The `kIsAlias` bit of the `com.apple.FinderInfo` attribute.
#[cfg(target_os = "macos")]
fn has_finder_alias_flag(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    const K_IS_ALIAS: u16 = 0x8000;
    let mut finder_info = [0u8; 32];
    std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|c_path| {
        // SAFETY: both pointers are valid for the call; the buffer length is
        // passed, and the attribute name is a NUL-terminated literal.
        let len = unsafe {
            libc::getxattr(
                c_path.as_ptr(),
                c"com.apple.FinderInfo".as_ptr(),
                finder_info.as_mut_ptr().cast(),
                finder_info.len(),
                0,
                0,
            )
        };
        len >= 10 && u16::from_be_bytes([finder_info[8], finder_info[9]]) & K_IS_ALIAS != 0
    })
}

/// Finder info exists only on macOS; elsewhere an alias file can only be
/// recognized by its bookmark data.
#[cfg(not(target_os = "macos"))]
fn has_finder_alias_flag(_path: &std::path::Path) -> bool {
    false
}

fn launches_when_opened(path: &std::path::Path, metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let launchable_extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            LAUNCHABLE_EXTENSIONS
                .iter()
                .any(|launchable| ext.eq_ignore_ascii_case(launchable))
        });
    launchable_extension || (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

pub(crate) fn open_path_blocking(
    path: &std::path::Path,
    line: Option<u32>,
    column: Option<u32>,
    editor: noa_config::FileLinkEditor,
) -> Result<(), String> {
    open_path_with(path, line, column, editor, |command| command.status())
}

fn open_path_with(
    path: &std::path::Path,
    line: Option<u32>,
    column: Option<u32>,
    editor: noa_config::FileLinkEditor,
    run: impl Fn(&mut std::process::Command) -> std::io::Result<std::process::ExitStatus>,
) -> Result<(), String> {
    if editor != noa_config::FileLinkEditor::Default && path.is_file() {
        // Each editor's config keyword is also its command name.
        let program = noa_config::ConfigKeyword::keyword(editor);
        let mut command = std::process::Command::new(program);
        command.args(editor_arguments(path, line, column, editor));
        match run(&mut command) {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => log::warn!(
                "file-link editor {} exited with {status}; using default application",
                program
            ),
            Err(err) => log::warn!(
                "could not launch file-link editor {}: {err}; using default application",
                program
            ),
        }
    }
    let path = openable_file_link(path)?;
    match run(std::process::Command::new(SYSTEM_OPEN_COMMAND).arg(&path)) {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("`{SYSTEM_OPEN_COMMAND}` failed ({status})")),
        Err(err) => Err(format!("`{SYSTEM_OPEN_COMMAND}` did not start: {err}")),
    }
}

fn editor_arguments(
    path: &std::path::Path,
    line: Option<u32>,
    column: Option<u32>,
    editor: noa_config::FileLinkEditor,
) -> Vec<std::ffi::OsString> {
    let mut args = Vec::new();
    let mut location = path.as_os_str().to_owned();
    if let Some(line) = line {
        if matches!(
            editor,
            noa_config::FileLinkEditor::Code | noa_config::FileLinkEditor::Cursor
        ) {
            args.push("--goto".into());
        }
        location.push(format!(":{}", line.max(1)));
        if let Some(column) = column {
            location.push(format!(":{}", column.max(1)));
        }
    }
    args.push(location);
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_receives_exact_location_as_one_argument() {
        use noa_config::FileLinkEditor;
        use std::ffi::OsString;
        let path = std::path::Path::new("/tmp/日本語 project/$(touch nope);file.rs");
        assert_eq!(
            editor_arguments(path, Some(42), Some(7), FileLinkEditor::Code),
            vec![
                OsString::from("--goto"),
                OsString::from("/tmp/日本語 project/$(touch nope);file.rs:42:7")
            ]
        );
        assert_eq!(
            editor_arguments(path, None, Some(7), FileLinkEditor::Cursor),
            vec![path.as_os_str().to_owned()]
        );
        assert_eq!(
            editor_arguments(path, Some(0), Some(0), FileLinkEditor::Zed),
            vec![OsString::from(
                "/tmp/日本語 project/$(touch nope);file.rs:1:1"
            )]
        );
    }

    #[test]
    fn file_links_refuse_what_open_would_run() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("noa-link-open-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Evil.app")).unwrap();
        let check = |name: &str, mode: u32| {
            let path = dir.join(name);
            if !path.exists() {
                std::fs::write(&path, b"x").unwrap();
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            launches_when_opened(&path, &std::fs::metadata(&path).unwrap())
        };
        assert!(!check("notes.md", 0o644));
        assert!(check("run.command", 0o644));
        assert!(check("Run.COMMAND", 0o644));
        assert!(check("payload", 0o755));
        let bundle = dir.join("Evil.app");
        assert!(launches_when_opened(
            &bundle,
            &std::fs::metadata(&bundle).unwrap()
        ));
        assert!(!launches_when_opened(
            &dir,
            &std::fs::metadata(&dir).unwrap()
        ));

        // A Finder alias opens whatever it references, so it is refused.
        let alias = dir.join("alias");
        std::fs::write(&alias, b"book\0\0\0\0mark\0\0\0\0").unwrap();
        assert!(openable_file_link(&alias).is_err());
        #[cfg(target_os = "macos")]
        {
            let flagged = dir.join("flagged");
            std::fs::write(&flagged, b"x").unwrap();
            let mut finder_info = [0u8; 32];
            finder_info[8] = 0x80;
            let c_path = std::ffi::CString::new(flagged.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: valid NUL-terminated path/name and an in-bounds buffer.
            let set = unsafe {
                libc::setxattr(
                    c_path.as_ptr(),
                    c"com.apple.FinderInfo".as_ptr(),
                    finder_info.as_ptr().cast(),
                    finder_info.len(),
                    0,
                    0,
                )
            };
            assert_eq!(set, 0);
            assert!(openable_file_link(&flagged).is_err());
        }

        // A bare-named symlink to a bundle is judged by its target.
        let link = dir.join("innocent");
        std::os::unix::fs::symlink(dir.join("Evil.app"), &link).unwrap();
        assert!(openable_file_link(&link).is_err());
        let doc_link = dir.join("doc");
        std::os::unix::fs::symlink(dir.join("notes.md"), &doc_link).unwrap();
        assert_eq!(
            openable_file_link(&doc_link).unwrap(),
            std::fs::canonicalize(dir.join("notes.md")).unwrap()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_path_is_not_opened_only_when_the_default_application_fails_too() {
        use noa_config::FileLinkEditor;
        use std::os::unix::process::ExitStatusExt;
        let name = format!("noa-link-open-{:032x}", rand::random::<u128>());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, b"x").unwrap();
        let programs_run = |editor, working: &[&str]| {
            let programs = std::cell::RefCell::new(Vec::new());
            let opened = open_path_with(&path, None, None, editor, |command| {
                let program = command.get_program().to_str().unwrap().to_owned();
                let code = if working.contains(&&program[..]) {
                    0
                } else {
                    1
                };
                programs.borrow_mut().push(program);
                Ok(std::process::ExitStatus::from_raw(code << 8))
            });
            (opened.is_ok(), programs.into_inner())
        };
        let both = ["code", SYSTEM_OPEN_COMMAND].map(str::to_owned).to_vec();
        for (editor, working, expected) in [
            (
                FileLinkEditor::Code,
                &["code"][..],
                (true, both[..1].to_vec()),
            ),
            (
                FileLinkEditor::Code,
                &[SYSTEM_OPEN_COMMAND],
                (true, both.clone()),
            ),
            (FileLinkEditor::Code, &[], (false, both.clone())),
            (FileLinkEditor::Default, &[], (false, both[1..].to_vec())),
        ] {
            assert_eq!(programs_run(editor, working), expected);
        }
        let absent = |_: &mut std::process::Command| Err(std::io::ErrorKind::NotFound.into());
        let opened = open_path_with(&path, None, None, FileLinkEditor::Code, absent);
        assert!(opened.unwrap_err().contains("did not start"));
        std::fs::remove_file(&path).unwrap();
    }

    fn through(uri: &str, local_port: u16) -> Option<(u16, String)> {
        let url = LoopbackUrl::parse(uri)?;
        Some((url.port().get(), url.through(local_port)))
    }

    #[test]
    fn a_loopback_url_keeps_everything_but_its_port() {
        for (uri, port, expected) in [
            ("http://localhost:3000", 3000, "http://localhost:5001"),
            (
                "http://localhost:3000/a/b?next=http://localhost:3000/#c:1",
                3000,
                "http://localhost:5001/a/b?next=http://localhost:3000/#c:1",
            ),
            (
                "http://localhost:3000?q=a@b",
                3000,
                "http://localhost:5001?q=a@b",
            ),
            ("http://localhost#top", 80, "http://localhost:5001#top"),
            ("http://127.0.0.1/", 80, "http://127.0.0.1:5001/"),
            ("https://localhost/x", 443, "https://localhost:5001/x"),
            ("http://localhost:/x", 80, "http://localhost:5001/x"),
            ("HTTPS://LocalHost:8443/X", 8443, "HTTPS://LocalHost:5001/X"),
            ("http://[::1]:3000/x", 3000, "http://[::1]:5001/x"),
            ("http://[::1]", 80, "http://[::1]:5001"),
            ("http://0.0.0.0:3000/x", 3000, "http://localhost:5001/x"),
        ] {
            assert_eq!(through(uri, 5001), Some((port, expected.to_owned())));
        }
    }

    #[test]
    fn a_loopback_url_whose_port_is_had_here_too_stays_as_it_is_written() {
        for (uri, port) in [
            ("http://localhost:3000/x", 3000),
            ("http://localhost/x", 80),
            ("https://[::1]:443/x", 443),
        ] {
            assert_eq!(through(uri, port), Some((port, uri.to_owned())));
        }
        let (_, any_address) = through("http://0.0.0.0:3000/x", 3000).unwrap();
        assert_eq!(any_address, "http://localhost:3000/x");
    }

    #[test]
    fn every_other_url_of_a_mirrored_pane_opens_as_it_is() {
        for uri in [
            "http://localhost.example.com:3000/",
            "http://example.com/http://localhost:3000",
            "http://localhost.:3000/",
            "http://127.0.0.2:3000/",
            "http://192.168.0.5:3000/",
            "http://[::2]:3000/",
            "http://[::1]x:3000/",
            "http://me@localhost:3000/",
            "http://me:secret@localhost:3000/",
            "http://localhost:3000@example.com/",
            "http://localhost:0/",
            "http://localhost:65536/",
            "http://localhost:+80/",
            "http://localhost:80a/",
            "http://localhost\\@example.com/",
            "http:localhost:3000",
            "ftp://localhost:3000/",
            "mailto:me@localhost",
            "localhost:3000",
            "",
        ] {
            let target = uri_target(uri, Some("home".parse().unwrap()));
            assert_eq!(target, LinkTarget::Uri(uri.to_owned()));
        }
    }

    #[test]
    fn only_a_pane_of_a_device_opens_a_loopback_url_on_its_host() {
        use crate::remote_attach::{RemotePaneIdentity, RemotePlace};
        let uri = "http://localhost:3000/";
        let as_it_is = LinkTarget::Uri(uri.to_owned());
        assert_eq!(uri_target(uri, None), as_it_is);

        let home: DeviceName = "home".parse().unwrap();
        let on_home = LinkTarget::OnDevice(home.clone(), LoopbackUrl::parse(uri).unwrap());
        let of_device = RemotePlace::Device(home).to_string();
        for (endpoint, expected) in [
            ("server.local:61771", as_it_is.clone()),
            ("127.0.0.1:61771", as_it_is),
            (&of_device, on_home),
        ] {
            let identity = RemotePaneIdentity {
                endpoint: endpoint.to_owned(),
                pane_id: 1,
                cached_title: None,
                server_instance: None,
            };
            assert_eq!(uri_target(uri, identity.device()), expected, "{endpoint}");
        }
    }

    #[test]
    fn only_a_pane_of_a_device_opens_a_file_uri_on_its_host() {
        let uri = "file://localhost/work/a%20b.txt";
        assert_eq!(uri_target(uri, None), LinkTarget::Uri(uri.to_owned()));
        let home: DeviceName = "home".parse().unwrap();
        for (uri, path) in [
            (uri, "/work/a b.txt"),
            ("file:///work/a", "/work/a"),
            ("file://home/work/a", "/work/a"),
            ("file://mac-mini.local/a", "file://mac-mini.local/a"),
        ] {
            let link = HostFileLink {
                path: path.to_owned(),
                confirmed: None,
                line: None,
                column: None,
            };
            assert_eq!(
                uri_target(uri, Some(home.clone())),
                LinkTarget::HostFile(link)
            );
        }
    }

    #[test]
    fn allows_http_https_and_mailto() {
        assert!(is_allowed_uri("http://example.com"));
        assert!(is_allowed_uri("https://example.com/path?q=1"));
        assert!(is_allowed_uri("mailto:someone@example.com"));
    }

    #[test]
    fn allows_scheme_case_insensitively() {
        assert!(is_allowed_uri("HTTPS://example.com"));
        assert!(is_allowed_uri("MailTo:someone@example.com"));
    }

    #[test]
    fn rejects_disallowed_schemes() {
        assert!(!is_allowed_uri("file:///etc/passwd"));
        assert!(!is_allowed_uri("javascript:alert(1)"));
        assert!(!is_allowed_uri("ftp://example.com"));
        assert!(!is_allowed_uri("data:text/html,<script>alert(1)</script>"));
    }

    #[test]
    fn rejects_scheme_lookalikes_without_the_colon_boundary() {
        // "httpx://" starts with "http" but is not the "http" scheme.
        assert!(!is_allowed_uri("httpx://evil.example.com"));
    }

    #[test]
    fn rejects_malformed_or_empty_uris() {
        assert!(!is_allowed_uri(""));
        assert!(!is_allowed_uri("http"));
        assert!(!is_allowed_uri("not a uri at all"));
    }
}
