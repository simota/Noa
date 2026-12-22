use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, ErrorCode, Result};
use crate::limits::MAX_URL_CHARS;

const NEVER_A_HOST: &[&str] = &[
    "about",
    "blob",
    "chrome",
    "data",
    "devtools",
    "file",
    "filesystem",
    "ftp",
    "javascript",
    "mailto",
    "view-source",
    "ws",
    "wss",
];

fn refused(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::NavigationRefused, message)
}

fn split_scheme(url: &str) -> Option<(String, &str)> {
    let (scheme, rest) = url.split_once(':')?;
    let mut letters = scheme.chars();
    let named = letters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && letters.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    named.then(|| (scheme.to_ascii_lowercase(), rest))
}

fn starts_with_port(rest: &str) -> bool {
    let port = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
}

pub fn normalize(input: &str, file_root: Option<&Path>) -> Result<String> {
    let entered = input.trim();
    if entered.is_empty() {
        return Err(refused("アドレスを入力してください"));
    }
    if entered.chars().count() > MAX_URL_CHARS {
        return Err(refused(format!(
            "アドレスが長すぎます（上限 {MAX_URL_CHARS} 文字）"
        )));
    }
    let names_a_host = |scheme: &str| !NEVER_A_HOST.contains(&scheme);
    let url = match split_scheme(entered) {
        Some((scheme, rest)) if starts_with_port(rest) && names_a_host(&scheme) => {
            format!("http://{entered}")
        }
        Some((scheme, rest)) => format!("{scheme}:{rest}"),
        None if entered.starts_with(['/', '.', '~', '\\', '?', '#']) => {
            return Err(refused(
                "http://、https:// または file:/// から始まるアドレスを入力してください",
            ));
        }
        None => format!("http://{entered}"),
    };
    check(&url, file_root)?;
    Ok(url.replace(' ', "%20"))
}

pub fn check(url: &str, file_root: Option<&Path>) -> Result<()> {
    if url.chars().any(char::is_control) {
        return Err(refused("アドレスに制御文字は使えません"));
    }
    match split_scheme(url) {
        Some((scheme, rest)) if scheme == "http" || scheme == "https" => check_host(rest),
        Some((scheme, rest)) if scheme == "file" => check_file(rest, file_root),
        Some((scheme, _)) => Err(refused(format!(
            "{scheme}: のアドレスは開けません。開けるのは http、https と Git ワークツリー内の file です"
        ))),
        None => Err(refused("http、https または file のアドレスではありません")),
    }
}

fn check_host(rest: &str) -> Result<()> {
    let authority = rest
        .strip_prefix("//")
        .and_then(|rest| rest.split(['/', '?', '#', '\\']).next())
        .unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() || host.starts_with(':') || authority.contains(char::is_whitespace) {
        return Err(refused("アドレスにホスト名がありません"));
    }
    Ok(())
}

fn check_file(rest: &str, file_root: Option<&Path>) -> Result<()> {
    let Some(root) = file_root else {
        return Err(refused(
            "file: のアドレスを開けるのは Git ワークツリーの中だけです。このディレクトリは Git ワークツリーではありません",
        ));
    };
    let encoded = rest
        .strip_prefix("//")
        .filter(|path| path.starts_with('/'))
        .ok_or_else(|| refused("file: のアドレスは file:/// に続く絶対パスで指定してください"))?;
    let path = local_path(encoded)?;
    let real = path.canonicalize().map_err(|error| {
        refused(format!(
            "ファイルを確認できません: {}: {error}",
            path.display()
        ))
    })?;
    if !real.starts_with(root) {
        return Err(refused(format!(
            "Git ワークツリーの外のファイルは開けません: {}",
            path.display()
        )));
    }
    Ok(())
}

fn local_path(encoded: &str) -> Result<PathBuf> {
    let encoded = encoded.split(['?', '#']).next().unwrap_or_default();
    if encoded.contains('\\') {
        return Err(refused("file: のアドレスに \\ は使えません"));
    }
    let mut path = PathBuf::from("/");
    for part in encoded.split('/') {
        let name = percent_decoded(part.as_bytes());
        if name.iter().any(|&byte| matches!(byte, b'/' | b'\\' | 0)) {
            return Err(refused(
                "file: のアドレスに区切り文字をエンコードした名前は使えません",
            ));
        }
        let name = PathBuf::from(OsString::from_vec(name));
        match name.components().next() {
            Some(Component::ParentDir) => {
                return Err(refused("file: のアドレスに .. は使えません"));
            }
            Some(Component::Normal(name)) => path.push(name),
            _ => {}
        }
    }
    Ok(path)
}

fn percent_decoded(text: &[u8]) -> Vec<u8> {
    let digit = |at: usize| {
        text.get(at)
            .and_then(|&byte| char::from(byte).to_digit(16))
            .map(|digit| digit as u8)
    };
    let mut decoded = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(&byte) = text.get(at) {
        match (byte, digit(at + 1), digit(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                decoded.push(high << 4 | low);
                at += 3;
            }
            _ => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    decoded
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::paths::file_root_of;
    use crate::testkit::{NotAWorktree, git, scratch, worktree};

    fn file_url(path: &Path) -> String {
        format!("file://{}", path.display())
    }

    fn assert_refused(url: &str, file_root: Option<&Path>) {
        for result in [normalize(url, file_root).map(drop), check(url, file_root)] {
            assert_eq!(
                result.map_err(|error| error.code),
                Err(ErrorCode::NavigationRefused),
                "{url}"
            );
        }
    }

    fn assert_opens(url: &str, file_root: &Path) {
        assert_eq!(normalize(url, Some(file_root)), Ok(url.to_owned()));
        assert_eq!(check(url, Some(file_root)), Ok(()));
    }

    struct Site {
        directory: tempfile::TempDir,
        root: PathBuf,
    }

    fn site() -> Site {
        let directory = worktree();
        let root = file_root_of(directory.path()).unwrap().unwrap();
        fs::create_dir(root.join("public")).unwrap();
        fs::write(root.join("public/index.html"), "<p>page</p>").unwrap();
        Site { directory, root }
    }

    fn assert_opens_no_file(directory: &Path) {
        let file_root = file_root_of(directory).unwrap();
        assert_eq!(file_root, None);
        let page = directory.join("page.html");
        fs::write(&page, "").unwrap();
        assert_refused("file:///etc/hosts", file_root.as_deref());
        assert_refused(
            &file_url(&page.canonicalize().unwrap()),
            file_root.as_deref(),
        );
    }

    #[test]
    fn a_host_without_a_scheme_is_opened_over_http() {
        for (input, url) in [
            ("localhost:3000", "http://localhost:3000"),
            ("  localhost:3000/a?b=1#c ", "http://localhost:3000/a?b=1#c"),
            ("localhost", "http://localhost"),
            ("127.0.0.1:8080", "http://127.0.0.1:8080"),
            ("[::1]:8080", "http://[::1]:8080"),
            ("example.com/a:b", "http://example.com/a:b"),
            ("my-host.local:5173", "http://my-host.local:5173"),
        ] {
            assert_eq!(normalize(input, None), Ok(url.to_owned()), "{input}");
        }
    }

    #[test]
    fn a_web_address_is_kept_with_its_scheme_in_lower_case() {
        for (input, url) in [
            ("http://localhost:3000/", "http://localhost:3000/"),
            ("HTTPS://Example.com/A", "https://Example.com/A"),
            ("https://example.com/a b", "https://example.com/a%20b"),
            ("https://example.com/日本語", "https://example.com/日本語"),
        ] {
            assert_eq!(normalize(input, None), Ok(url.to_owned()));
        }
    }

    #[test]
    fn an_address_without_a_host_is_refused() {
        for url in [
            "http:",
            "http://",
            "http:///path",
            "https://:80/",
            "http://user@/",
            "http:host",
            "http://a b/",
        ] {
            assert_refused(url, None);
        }
        for input in [
            "",
            "   ",
            "/etc/hosts",
            "./index.html",
            "../x",
            "//host/x",
            "~/x",
        ] {
            assert_eq!(
                normalize(input, None).unwrap_err().code,
                ErrorCode::NavigationRefused,
                "{input}"
            );
        }
    }

    #[test]
    fn an_address_that_is_too_long_or_holds_control_characters_is_refused() {
        let long = format!("http://localhost/{}", "a".repeat(MAX_URL_CHARS));
        assert_eq!(
            normalize(&long, None).unwrap_err().code,
            ErrorCode::NavigationRefused
        );
        assert_eq!(check(&long, None), Ok(()));
        assert_refused("http://localhost/\u{0}", None);
        assert_refused("http://local\nhost/", None);
    }

    #[test]
    fn a_script_address_is_refused() {
        for url in ["javascript:alert(1)", "JavaScript:alert(1)", "javascript:1"] {
            assert_refused(url, None);
        }
    }

    #[test]
    fn a_data_address_is_refused() {
        assert_refused("data:text/html,<p>x</p>", None);
        assert_refused("data:1", None);
    }

    #[test]
    fn a_blob_address_is_refused() {
        assert_refused("blob:http://localhost:3000/0b5c", None);
    }

    #[test]
    fn a_blank_address_is_refused() {
        assert_refused("about:blank", None);
        assert_refused("about:srcdoc", None);
    }

    #[test]
    fn a_browser_address_is_refused() {
        for url in [
            "chrome://settings",
            "chrome:version",
            "chrome-error://chromewebdata/",
            "devtools://devtools/bundled/inspector.html",
        ] {
            assert_refused(url, None);
        }
    }

    #[test]
    fn a_source_view_is_refused_whatever_it_shows() {
        let site = site();
        let page = file_url(&site.root.join("public/index.html"));
        assert_refused("view-source:http://localhost:3000", None);
        assert_refused(&format!("view-source:{page}"), Some(&site.root));
        assert_refused("filesystem:http://localhost/temporary/x", None);
    }

    #[test]
    fn a_file_inside_the_worktree_opens() {
        let site = site();
        let page = file_url(&site.root.join("public/index.html"));
        assert_opens(&page, &site.root);
        assert_opens(&format!("{page}?a=/../../etc/hosts#/../x"), &site.root);
        assert_eq!(
            normalize(&page.replace("file:", "FILE:"), Some(&site.root)),
            Ok(page)
        );
    }

    #[test]
    fn a_file_name_may_be_percent_encoded() {
        let site = site();
        for name in [
            "a b.html",
            "日本語.html",
            "100%.html",
            "...html",
            "a..b.html",
        ] {
            fs::write(site.root.join(name), "").unwrap();
        }
        let root = file_url(&site.root);
        for name in [
            "a%20b.html",
            "%E6%97%A5%E6%9C%AC%E8%AA%9E.html",
            "日本語.html",
            "100%.html",
            "100%25.html",
            "...html",
            "a..b.html",
        ] {
            assert_opens(&format!("{root}/{name}"), &site.root);
        }
        assert_eq!(
            normalize(&format!("{root}/a b.html"), Some(&site.root)),
            Ok(format!("{root}/a%20b.html"))
        );
    }

    #[test]
    fn a_file_outside_the_worktree_is_refused() {
        let site = site();
        assert_refused("file:///etc/hosts", Some(&site.root));
        assert_refused("file:///", Some(&site.root));
        let beside = PathBuf::from(format!("{}-beside", site.root.display()));
        fs::write(&beside, "").unwrap();
        assert_refused(&file_url(&beside), Some(&site.root));
        fs::remove_file(&beside).unwrap();
    }

    #[test]
    fn a_file_on_another_host_and_a_file_address_without_three_slashes_are_refused() {
        let site = site();
        let page = site.root.join("public/index.html");
        let page = page.display();
        for url in [
            "file://host/x".to_owned(),
            format!("file://host{page}"),
            format!("file://localhost{page}"),
            format!("file:{page}"),
            format!("file:/{page}"),
            "file:etc/hosts".to_owned(),
            "file:".to_owned(),
        ] {
            assert_refused(&url, Some(&site.root));
        }
    }

    #[test]
    fn a_step_to_the_parent_is_refused_even_when_it_stays_inside() {
        let site = site();
        let root = file_url(&site.root);
        for path in [
            "../x",
            "public/../../x",
            "public/../public/index.html",
            "public/..",
        ] {
            assert_refused(&format!("{root}/{path}"), Some(&site.root));
        }
    }

    #[test]
    fn an_encoded_step_to_the_parent_is_refused() {
        let site = site();
        let root = file_url(&site.root);
        for path in [
            "%2e%2e/x",
            "%2E%2E/x",
            ".%2e/x",
            "%2e./x",
            "public/%2e%2e/%2e%2e/x",
            "public%2f..%2f..%2fx",
            "public%2Findex.html",
            "public\\..\\..\\x",
            "public%5c..%5cx",
            "public/index.html%00",
        ] {
            assert_refused(&format!("{root}/{path}"), Some(&site.root));
        }
    }

    #[test]
    fn a_link_that_leaves_the_worktree_is_refused_and_one_inside_opens() {
        let site = site();
        symlink("/etc", site.root.join("system")).unwrap();
        symlink("/etc/hosts", site.root.join("hosts.html")).unwrap();
        symlink("public/index.html", site.root.join("home.html")).unwrap();
        let root = file_url(&site.root);
        assert_refused(&format!("{root}/system/hosts"), Some(&site.root));
        assert_refused(&format!("{root}/hosts.html"), Some(&site.root));
        assert_opens(&format!("{root}/home.html"), &site.root);
    }

    #[test]
    fn a_worktree_replaced_by_a_link_opens_nothing_the_link_leads_to() {
        let parent = scratch();
        let parent = parent.path().canonicalize().unwrap();
        let (site, moved, other) = (
            parent.join("site"),
            parent.join("moved"),
            parent.join("other"),
        );
        git(
            &parent,
            &["init".as_ref(), "--quiet".as_ref(), site.as_os_str()],
        );
        let root = file_root_of(&site).unwrap().unwrap();
        fs::write(site.join("page.html"), "").unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("page.html"), "").unwrap();
        assert_opens(&file_url(&site.join("page.html")), &root);
        assert_refused(&file_url(&other.join("page.html")), Some(&root));

        fs::rename(&site, &moved).unwrap();
        symlink(&other, &site).unwrap();
        for directory in [&other, &site, &moved] {
            assert_refused(&file_url(&directory.join("page.html")), Some(&root));
        }
    }

    #[test]
    fn a_missing_file_is_refused() {
        let site = site();
        assert_refused(&file_url(&site.root.join("missing.html")), Some(&site.root));
    }

    #[test]
    fn a_file_in_a_linked_worktree_opens_and_one_of_its_repository_does_not() {
        let site = site();
        let parent = scratch();
        let linked = parent.path().join("linked");
        git(
            site.directory.path(),
            &[
                "worktree".as_ref(),
                "add".as_ref(),
                "--detach".as_ref(),
                linked.as_os_str(),
            ],
        );
        fs::write(linked.join("page.html"), "").unwrap();
        let root = file_root_of(&linked).unwrap().unwrap();
        assert_opens(&file_url(&root.join("page.html")), &root);
        assert_refused(&file_url(&site.root.join("public/index.html")), Some(&root));
    }

    #[test]
    fn without_a_file_root_every_file_is_refused_and_the_web_is_not() {
        let site = site();
        let page = file_url(&site.root.join("public/index.html"));
        for url in [page.as_str(), "file:///", "file:///etc/hosts", "file:"] {
            assert_refused(url, None);
        }
        for url in ["http://localhost:3000/", "https://example.com/"] {
            assert_eq!(normalize(url, None), Ok(url.to_owned()));
            assert_eq!(check(url, None), Ok(()));
        }
        assert!(check(&page, None).unwrap_err().message.contains("Git"));
    }

    #[test]
    fn a_session_for_the_root_directory_opens_no_file() {
        let file_root = file_root_of(Path::new("/")).unwrap();
        let page = scratch();
        let page = page.path().canonicalize().unwrap().join("page.html");
        fs::write(&page, "").unwrap();
        assert_refused("file:///etc/hosts", file_root.as_deref());
        assert_refused(&file_url(&page), file_root.as_deref());
    }

    #[test]
    fn a_session_for_a_home_directory_without_a_repository_opens_no_file() {
        assert_opens_no_file(NotAWorktree::WithoutGit.make().path());
    }

    #[test]
    fn a_session_for_a_directory_with_an_empty_git_directory_opens_no_file() {
        assert_opens_no_file(NotAWorktree::EmptyGit.make().path());
    }

    #[test]
    fn a_session_for_a_directory_with_a_bare_repository_opens_no_file() {
        assert_opens_no_file(NotAWorktree::BareGit.make().path());
    }
}
