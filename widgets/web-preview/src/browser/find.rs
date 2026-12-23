use std::ffi::{CString, OsStr};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::error::{Error, ErrorCode, Result};

pub const OVERRIDE_VARIABLE: &str = "NOA_WEB_PREVIEW_BROWSER";

#[cfg(target_os = "macos")]
const EXECUTABLES: &[&str] = &[
    "Google Chrome.app/Contents/MacOS/Google Chrome",
    "Chromium.app/Contents/MacOS/Chromium",
    "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "Brave Browser.app/Contents/MacOS/Brave Browser",
];
#[cfg(not(target_os = "macos"))]
const EXECUTABLES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "microsoft-edge",
    "microsoft-edge-stable",
    "brave-browser",
    "brave",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    pub browser: Option<PathBuf>,
    pub searched: Vec<String>,
}

#[cfg(target_os = "macos")]
pub fn default_roots() -> Vec<PathBuf> {
    std::iter::once(PathBuf::from("/Applications"))
        .chain(dirs::home_dir().map(|home| home.join("Applications")))
        .collect()
}

#[cfg(not(target_os = "macos"))]
pub fn default_roots() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default()
}

pub fn find(
    explicit: Option<&Path>,
    env: Option<&OsStr>,
    saved: Option<&Path>,
    roots: &[PathBuf],
) -> Result<Search> {
    let overrides = [
        ("--browser", explicit),
        (OVERRIDE_VARIABLE, env.map(Path::new)),
        ("settings.json の browser", saved),
    ];
    for (origin, path) in overrides {
        if let Some(path) = path {
            return match unusable(path) {
                None => Ok(Search {
                    browser: Some(path.to_owned()),
                    searched: vec![path.display().to_string()],
                }),
                Some(reason) => Err(Error::new(
                    ErrorCode::NoBrowser,
                    format!(
                        "{origin} で指定されたブラウザを使えません: {}: {reason}",
                        path.display()
                    ),
                )),
            };
        }
    }
    let mut searched = Vec::new();
    for executable in EXECUTABLES {
        for root in roots {
            let candidate = root.join(executable);
            searched.push(candidate.display().to_string());
            if unusable(&candidate).is_none() {
                return Ok(Search {
                    browser: Some(candidate),
                    searched,
                });
            }
        }
    }
    Ok(Search {
        browser: None,
        searched,
    })
}

fn unusable(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return Some("絶対パスで指定してください".into());
    }
    match fs::metadata(path) {
        Err(error) => Some(error.to_string()),
        Ok(metadata) if !metadata.is_file() => Some("ファイルではありません".into()),
        Ok(_) if !may_execute(path) => Some("実行できるファイルではありません".into()),
        Ok(_) => None,
    }
}

fn may_execute(path: &Path) -> bool {
    CString::new(path.as_os_str().as_bytes()).is_ok_and(|path| {
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0 }
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testkit::scratch;

    fn install(path: &Path, mode: u32) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        path.to_owned()
    }

    #[test]
    fn overrides_go_before_installed_browsers_in_their_order() {
        let base = scratch();
        let named = |name: &str| install(&base.path().join(name), 0o755);
        let (explicit, env, saved) = (named("explicit"), named("env"), named("saved"));
        let installed = named(EXECUTABLES[0]);
        let roots = [base.path().to_owned()];
        for (given, expected) in [
            ((Some(&explicit), Some(&env), Some(&saved)), &explicit),
            ((None, Some(&env), Some(&saved)), &env),
            ((None, None, Some(&saved)), &saved),
            ((None, None, None), &installed),
        ] {
            let found = find(
                given.0.map(PathBuf::as_path),
                given.1.map(|path| path.as_os_str()),
                given.2.map(PathBuf::as_path),
                &roots,
            )
            .unwrap();
            assert_eq!(found.browser.as_ref(), Some(expected));
        }
    }

    #[test]
    fn a_bad_override_is_an_error_and_not_a_fallback() {
        let base = scratch();
        let good = install(&base.path().join("good"), 0o755);
        install(&base.path().join(EXECUTABLES[0]), 0o755);
        let plain = install(&base.path().join("plain"), 0o644);
        let for_others = install(&base.path().join("for-others"), 0o601);
        let roots = [base.path().to_owned()];
        for bad in [
            Path::new("good"),
            Path::new(""),
            base.path(),
            &plain,
            &for_others,
            &base.path().join("missing"),
        ] {
            for (origin, result) in [
                (
                    "--browser",
                    find(Some(bad), Some(good.as_os_str()), Some(&good), &roots),
                ),
                (
                    OVERRIDE_VARIABLE,
                    find(None, Some(bad.as_os_str()), Some(&good), &roots),
                ),
                ("settings.json", find(None, None, Some(bad), &roots)),
            ] {
                let error = result.unwrap_err();
                assert_eq!(error.code, ErrorCode::NoBrowser, "{}", bad.display());
                assert!(error.message.starts_with(origin), "{error}");
            }
        }
    }

    #[test]
    fn a_browser_in_any_root_goes_before_the_next_browser() {
        let (first, second) = (scratch(), scratch());
        let roots = [first.path().to_owned(), second.path().to_owned()];
        let later = install(&first.path().join(EXECUTABLES[1]), 0o755);
        let earlier = install(&second.path().join(EXECUTABLES[0]), 0o755);
        assert_eq!(
            find(None, None, None, &roots).unwrap().browser,
            Some(earlier.clone())
        );
        for unusable in [0o644, 0o601] {
            fs::set_permissions(&earlier, fs::Permissions::from_mode(unusable)).unwrap();
            assert_eq!(
                find(None, None, None, &roots).unwrap().browser.as_ref(),
                Some(&later)
            );
        }
    }

    #[test]
    fn nothing_found_names_every_path_searched() {
        let (first, second) = (scratch(), scratch());
        let roots = [first.path().to_owned(), second.path().to_owned()];
        let found = find(None, None, None, &roots).unwrap();
        assert_eq!(found.browser, None);
        assert_eq!(found.searched.len(), EXECUTABLES.len() * roots.len());
        assert_eq!(
            found.searched[1],
            second.path().join(EXECUTABLES[0]).display().to_string()
        );
    }
}
