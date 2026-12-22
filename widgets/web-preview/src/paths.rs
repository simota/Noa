use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::error::{Error, ErrorCode, Result};

const RUNTIME_DIR: &str = "NOA_WEB_PREVIEW_RUNTIME_DIR";
const STATE_DIR: &str = "NOA_WEB_PREVIEW_STATE_DIR";
const DEFAULT_RUNTIME_DIR: &str = "/tmp";
const KEY_DIGITS: usize = 24;
const MAX_SOCKET_PATH: usize = 103;
const LOCK_ATTEMPTS: usize = 8;

fn storage(what: &str, path: &Path, error: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Storage,
        format!("{what}: {}: {error}", path.display()),
    )
}

fn canonical_directory(directory: &Path) -> Result<PathBuf> {
    let refused = |reason: String| {
        Error::new(
            ErrorCode::NotFound,
            format!(
                "ディレクトリを開けません: {}: {reason}",
                directory.display()
            ),
        )
    };
    let canonical = directory
        .canonicalize()
        .map_err(|error| refused(error.to_string()))?;
    if !canonical.is_dir() {
        return Err(refused("ディレクトリではありません".into()));
    }
    Ok(canonical)
}

pub fn identity_of(directory: &Path) -> Result<PathBuf> {
    let canonical = canonical_directory(directory)?;
    Ok(worktree_top(&canonical).unwrap_or(canonical))
}

pub fn file_root_of(directory: &Path) -> Result<Option<PathBuf>> {
    Ok(worktree_top(&canonical_directory(directory)?))
}

fn worktree_top(canonical: &Path) -> Option<PathBuf> {
    let mut git = Command::new("git");
    git.arg("-C")
        .arg(canonical)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    let output = git.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let mut named = output.stdout;
    if named.last() == Some(&b'\n') {
        named.pop();
    }
    let named = PathBuf::from(OsString::from_vec(named));
    if !named.is_absolute() {
        return None;
    }
    let top = named.canonicalize().ok()?;
    canonical.starts_with(&top).then_some(top)
}

pub fn key_of(identity: &Path) -> String {
    let digest = Sha256::digest(identity.as_os_str().as_bytes());
    let mut key: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    key.truncate(KEY_DIGITS);
    key
}

pub fn socket_path(identity: &Path) -> Result<PathBuf> {
    let base = std::env::var_os(RUNTIME_DIR).unwrap_or_else(|| DEFAULT_RUNTIME_DIR.into());
    socket_path_in(Path::new(&base), identity)
}

fn socket_path_in(base: &Path, identity: &Path) -> Result<PathBuf> {
    let base = base
        .canonicalize()
        .map_err(|error| storage("通信先を確認できません", base, error))?;
    let directory = base.join(format!("noa-web-preview-{}", current_user()));
    let socket = directory.join(format!("{}.sock", key_of(identity)));
    if socket.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(storage(
            "通信先のパスが長すぎます",
            &socket,
            format!("上限は {MAX_SOCKET_PATH} バイトです"),
        ));
    }
    private_dir(&directory)?;
    Ok(socket)
}

pub fn state_dir(identity: &Path) -> Result<PathBuf> {
    let state = std::env::var_os(STATE_DIR)
        .map(PathBuf::from)
        .or_else(|| dirs::data_dir().map(|data| data.join("noa/web-preview")))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Storage,
                "状態を保存するディレクトリが見つかりません",
            )
        })?;
    state_dir_in(&state, identity)
}

fn state_dir_in(state: &Path, identity: &Path) -> Result<PathBuf> {
    private_dir(state)?;
    let directory = state.join(key_of(identity));
    private_dir(&directory)?;
    Ok(directory)
}

fn current_user() -> libc::uid_t {
    // SAFETY: geteuid has no arguments and accesses no caller memory.
    unsafe { libc::geteuid() }
}

pub fn private_dir(path: &Path) -> Result<()> {
    let path = path.components().as_path();
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| storage("ディレクトリを作成できません", path, error))?;
    let metadata = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .and_then(|directory| directory.metadata())
        .map_err(|error| storage("ディレクトリを開けません", path, error))?;
    if metadata.uid() != current_user() || metadata.mode() & 0o077 != 0 {
        return Err(storage(
            "ディレクトリを使えません",
            path,
            "このユーザーだけが利用できる必要があります（0700）",
        ));
    }
    Ok(())
}

pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let failed = |error: io::Error| storage("ファイルを保存できません", path, error);
    let name = path
        .file_name()
        .ok_or_else(|| failed(io::ErrorKind::InvalidInput.into()))?;
    let mut draft_name = OsString::from(".");
    draft_name.push(name);
    draft_name.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let draft = path.with_file_name(&draft_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)
        .map_err(failed)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&draft, path))
        .map_err(|error| match fs::remove_file(&draft) {
            Ok(()) => failed(error),
            Err(left) => failed(io::Error::other(format!(
                "{error}（{} が残りました: {left}）",
                OsStr::to_string_lossy(&draft_name)
            ))),
        })
}

#[derive(Debug)]
pub struct Lease {
    locked: File,
}

impl Lease {
    pub fn try_acquire(path: &Path) -> Result<Option<Lease>> {
        let failed = |error: io::Error| storage("ロックを取得できません", path, error);
        for _ in 0..LOCK_ATTEMPTS {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
                .map_err(failed)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => return Err(failed(error)),
            }
            if names_file(path, &file).map_err(failed)? {
                return Ok(Some(Lease { locked: file }));
            }
        }
        Err(failed(io::Error::other(
            "ロックファイルが繰り返し置き換えられました",
        )))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.locked.unlock();
    }
}

fn names_file(path: &Path, file: &File) -> io::Result<bool> {
    let held = file.metadata()?;
    match fs::symlink_metadata(path) {
        Ok(named) => Ok((named.dev(), named.ino()) == (held.dev(), held.ino())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::testkit::{NotAWorktree, git, scratch, short_scratch, worktree};

    const CHILD_DIRECTORY: &str = "NOA_WEB_PREVIEW_TEST_DIRECTORY";

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_root_directory_is_no_worktree() {
        assert_eq!(file_root_of(Path::new("/")), Ok(None));
        assert_eq!(identity_of(Path::new("/")), Ok(PathBuf::from("/")));
    }

    #[test]
    fn a_directory_without_a_repository_has_an_identity_and_no_file_root() {
        let home = NotAWorktree::WithoutGit.make();
        assert_eq!(file_root_of(home.path()), Ok(None));
        assert_eq!(
            identity_of(home.path()),
            Ok(home.path().canonicalize().unwrap())
        );
    }

    #[test]
    fn an_empty_git_directory_makes_no_worktree() {
        let directory = NotAWorktree::EmptyGit.make();
        assert!(directory.path().join(".git").is_dir());
        assert_eq!(file_root_of(directory.path()), Ok(None));
        assert_eq!(
            identity_of(directory.path()),
            Ok(directory.path().canonicalize().unwrap())
        );
    }

    #[test]
    fn a_bare_repository_in_git_makes_no_worktree() {
        let directory = NotAWorktree::BareGit.make();
        assert!(directory.path().join(".git/HEAD").is_file());
        assert_eq!(file_root_of(directory.path()), Ok(None));
        assert_eq!(
            identity_of(directory.path()),
            Ok(directory.path().canonicalize().unwrap())
        );
    }

    #[test]
    fn a_worktree_that_does_not_hold_the_directory_is_no_file_root() {
        let repository = worktree();
        let elsewhere = scratch();
        git(
            repository.path(),
            &[
                OsStr::new("config"),
                OsStr::new("core.worktree"),
                elsewhere.path().as_os_str(),
            ],
        );
        assert_eq!(file_root_of(repository.path()), Ok(None));
        assert_eq!(
            identity_of(repository.path()),
            Ok(repository.path().canonicalize().unwrap())
        );
    }

    #[test]
    fn a_worktree_is_found_from_its_top_and_from_a_subdirectory() {
        let repository = worktree();
        let nested = repository.path().join("src/日本語");
        fs::create_dir_all(&nested).unwrap();
        let top = repository.path().canonicalize().unwrap();
        for directory in [repository.path(), &nested] {
            assert_eq!(file_root_of(directory), Ok(Some(top.clone())));
            assert_eq!(identity_of(directory), Ok(top.clone()));
        }
    }

    #[test]
    fn a_linked_worktree_is_its_own_file_root() {
        let repository = worktree();
        let parent = scratch();
        let linked = parent.path().join("linked");
        git(
            repository.path(),
            &[
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--detach"),
                linked.as_os_str(),
            ],
        );
        let nested = linked.join("site");
        fs::create_dir(&nested).unwrap();
        let top = linked.canonicalize().unwrap();
        assert_eq!(file_root_of(&nested), Ok(Some(top.clone())));
        assert_ne!(identity_of(repository.path()).unwrap(), top);
    }

    #[test]
    fn an_inherited_git_dir_makes_no_worktree() {
        if let Some(directory) = std::env::var_os(CHILD_DIRECTORY) {
            assert!(std::env::var_os("GIT_DIR").is_some());
            assert_eq!(file_root_of(Path::new(&directory)), Ok(None));
            return;
        }
        let repository = worktree();
        let outside = scratch();
        let git_dir = repository.path().join(".git");
        let believed = Command::new("git")
            .arg("-C")
            .arg(outside.path())
            .args(["rev-parse", "--show-toplevel"])
            .env("GIT_DIR", &git_dir)
            .output()
            .unwrap();
        assert!(believed.status.success(), "{believed:?}");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "paths::tests::an_inherited_git_dir_makes_no_worktree",
            ])
            .env("GIT_DIR", &git_dir)
            .env(CHILD_DIRECTORY, outside.path())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && said.contains("1 passed"),
            "{said}"
        );
    }

    #[test]
    fn a_missing_directory_and_a_file_are_refused() {
        let directory = scratch();
        let file = directory.path().join("file");
        fs::write(&file, "").unwrap();
        for path in [file, directory.path().join("missing")] {
            assert_eq!(identity_of(&path).unwrap_err().code, ErrorCode::NotFound);
            assert_eq!(file_root_of(&path).unwrap_err().code, ErrorCode::NotFound);
        }
    }

    #[test]
    fn a_key_is_24_hex_digits_of_the_whole_path() {
        let key = key_of(Path::new("/repo"));
        assert_eq!(key, &format!("{:x}", Sha256::digest("/repo"))[..KEY_DIGITS]);
        assert_ne!(key, key_of(Path::new("/repo2")));
    }

    #[test]
    fn a_socket_lies_in_a_private_directory_of_the_user() {
        let base = short_scratch();
        let socket = socket_path_in(base.path(), Path::new("/repo")).unwrap();
        assert_eq!(mode(socket.parent().unwrap()), 0o700);
        assert_eq!(
            socket.file_name().unwrap().to_str().unwrap(),
            format!("{}.sock", key_of(Path::new("/repo")))
        );
        assert!(!socket.exists());
    }

    #[test]
    fn a_socket_path_over_the_system_limit_is_refused() {
        let base = short_scratch();
        let long = base.path().join("x".repeat(MAX_SOCKET_PATH));
        fs::create_dir(&long).unwrap();
        let error = socket_path_in(&long, Path::new("/repo")).unwrap_err();
        assert_eq!(error.code, ErrorCode::Storage);
        assert_eq!(fs::read_dir(&long).unwrap().count(), 0);
    }

    #[test]
    fn the_state_of_each_session_is_private() {
        let base = scratch();
        let state = base.path().join("noa/web-preview");
        let directory = state_dir_in(&state, Path::new("/repo")).unwrap();
        assert_eq!(directory, state.join(key_of(Path::new("/repo"))));
        assert_eq!((mode(&state), mode(&directory)), (0o700, 0o700));
    }

    #[test]
    fn a_directory_that_others_can_enter_is_refused_and_left_as_it_is() {
        let base = scratch();
        let open = base.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(private_dir(&open).unwrap_err().code, ErrorCode::Storage);
        assert_eq!(mode(&open), 0o755);
    }

    #[test]
    fn a_link_to_a_private_directory_is_refused() {
        let base = scratch();
        let real = base.path().join("real");
        private_dir(&real).unwrap();
        let link = base.path().join("link");
        symlink(&real, &link).unwrap();
        assert_eq!(private_dir(&link).unwrap_err().code, ErrorCode::Storage);
        for suffix in ["", "."] {
            assert_eq!(
                private_dir(&link.join(suffix)).unwrap_err().code,
                ErrorCode::Storage
            );
        }
        assert_eq!(private_dir(&real), Ok(()));
    }

    #[test]
    fn a_private_file_replaces_the_old_one_and_a_link_whole() {
        let base = scratch();
        let path = base.path().join("settings.json");
        write_private(&path, b"first").unwrap();
        write_private(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(mode(&path), 0o600);
        let other = base.path().join("other");
        fs::write(&other, "kept").unwrap();
        let link = base.path().join("link");
        symlink(&other, &link).unwrap();
        write_private(&link, b"new").unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"kept");
        assert_eq!(fs::read(&link).unwrap(), b"new");
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_failed_write_leaves_no_draft_behind() {
        let base = scratch();
        let occupied = base.path().join("directory");
        fs::create_dir(&occupied).unwrap();
        assert_eq!(
            write_private(&occupied, b"x").unwrap_err().code,
            ErrorCode::Storage
        );
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_lease_has_one_holder_at_a_time() {
        let base = scratch();
        let path = base.path().join("session.lock");
        let held = Lease::try_acquire(&path).unwrap().unwrap();
        assert!(Lease::try_acquire(&path).unwrap().is_none());
        drop(held);
        assert!(Lease::try_acquire(&path).unwrap().is_some());
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn a_released_lease_is_free_while_a_child_still_holds_its_descriptor() {
        let base = scratch();
        let path = base.path().join("session.lock");
        let held = Lease::try_acquire(&path).unwrap().unwrap();
        let inherited = held.locked.try_clone().unwrap();
        drop(held);
        assert!(Lease::try_acquire(&path).unwrap().is_some());
        drop(inherited);
    }

    #[test]
    fn a_lease_on_a_deleted_file_does_not_block_the_next_one() {
        let base = scratch();
        let path = base.path().join("session.lock");
        let old = Lease::try_acquire(&path).unwrap().unwrap();
        fs::remove_file(&path).unwrap();
        let new = Lease::try_acquire(&path).unwrap().unwrap();
        assert!(!names_file(&path, &old.locked).unwrap());
        assert!(names_file(&path, &new.locked).unwrap());
    }
}
