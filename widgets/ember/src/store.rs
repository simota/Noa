//! Private files, durable generations, and one process-wide writer lease.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{Artifact, MAX_CONTEXT_BYTES, MAX_STATE_BYTES, SCHEMA_VERSION, State};

/// The schema-1 manifest is copied here when a schema-1 store is loaded, and
/// removed once the first schema-2 generation is committed (D14).
const V1_MANIFEST: &str = "state.v1.json";

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn name(value: &OsStr) -> Result<CString, String> {
    CString::new(value.as_bytes()).map_err(|_| "保存名にNULがあります".into())
}

pub(crate) fn directory(path: &Path, create: bool) -> Result<File, String> {
    if !path.is_absolute() {
        return Err("保存先には絶対パスが必要です".into());
    }
    let mut current = File::open("/").map_err(|e| e.to_string())?;
    for component in path.components() {
        let component = match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(s) => s,
            _ => return Err("親ディレクトリを含む保存先は使えません".into()),
        };
        let part = name(component)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        // SAFETY: the descriptor is retained while resolving this one component.
        let mut fd = unsafe { libc::openat(current.as_raw_fd(), part.as_ptr(), flags) };
        if fd < 0
            && create
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound
        {
            // SAFETY: the name is a single NUL-terminated component.
            if unsafe { libc::mkdirat(current.as_raw_fd(), part.as_ptr(), 0o700) } < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
            current.sync_all().map_err(|e| e.to_string())?;
            // SAFETY: links introduced during creation are refused here too.
            fd = unsafe { libc::openat(current.as_raw_fd(), part.as_ptr(), flags) };
        }
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: openat returned an owned descriptor.
        current = unsafe { File::from_raw_fd(fd) };
    }
    Ok(current)
}

pub fn private_directory(path: &Path) -> Result<(), String> {
    let file = directory(path, true)?;
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    // SAFETY: geteuid has no arguments and does not access user memory.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err("保存先の所有者が現在のユーザーではありません".into());
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())
}

pub fn read(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, String> {
    let parent = path.parent().ok_or("読込先が不正です")?;
    let dir = directory(parent, false)?;
    let filename = name(path.file_name().ok_or("読込名が不正です")?)?;
    // SAFETY: a single leaf is opened beneath the retained directory.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            filename.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error.to_string());
    }
    // SAFETY: openat returned an owned descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err("通常ファイルまたはサイズ上限を確認してください".into());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err("ファイルが読込中にサイズ上限を超えました".into());
    }
    Ok(Some(bytes))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("保存先が不正です")?;
    let dir = directory(parent, true)?;
    let filename = name(path.file_name().ok_or("保存名が不正です")?)?;
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && (!meta.is_file() || meta.file_type().is_symlink())
    {
        return Err("通常ファイルでない保存先は上書きしません".into());
    }
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let temp = CString::new(format!(
        ".ember-{}-{}-{}.tmp",
        std::process::id(),
        crate::model::now(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
    .map_err(|e| e.to_string())?;
    // SAFETY: exclusive creation under an already opened directory.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            temp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: openat returned an owned descriptor.
    let mut file = unsafe { File::from_raw_fd(fd) };
    let result = (|| {
        file.write_all(bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        // SAFETY: both names are sibling leaves under the retained directory.
        if unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temp.as_ptr(),
                dir.as_raw_fd(),
                filename.as_ptr(),
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        dir.sync_all().map_err(|e| e.to_string())
    })();
    if result.is_err() {
        // SAFETY: only this call's uniquely created temporary leaf is removed.
        unsafe {
            libc::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0);
        }
    }
    result
}

pub struct Lease(File);

impl Lease {
    pub fn acquire(path: &Path) -> Result<Option<Self>, String> {
        let parent = directory(path.parent().ok_or("ロック先が不正です")?, true)?;
        let filename = name(path.file_name().ok_or("ロック名が不正です")?)?;
        // SAFETY: a link-refusing leaf under an opened parent directory.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                filename.as_ptr(),
                libc::O_RDWR
                    | libc::O_CREAT
                    | libc::O_CLOEXEC
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK,
                0o600,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: openat returned an owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        if !file.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("実行ロックが通常ファイルではありません".into());
        }
        loop {
            // SAFETY: the live file is kept for the lifetime of this lease.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Some(Self(file)));
            }
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return if e.kind() == std::io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(e.to_string())
            };
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // SAFETY: releasing only the lock this value owns.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    revision: u64,
    snapshot: String,
    digest: String,
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        private_directory(&root)?;
        private_directory(&root.join("artifacts"))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn load(&self) -> Result<State, String> {
        let Some(bytes) = read(&self.root.join("state.json"), 16 * 1024)? else {
            // An interrupted first commit may leave an orphan generation. It
            // is preserved for inspection rather than silently reset to empty.
            if std::fs::read_dir(&self.root)
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().starts_with("snapshot-"))
            {
                return Err(
                    "保存 manifest がありません。残っている世代を上書きせず保持しました".into(),
                );
            }
            return Ok(State::default());
        };
        let manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|_| "保存 manifest が壊れています")?;
        let v1 = manifest.schema_version == 1;
        if !(v1 || manifest.schema_version == SCHEMA_VERSION)
            || manifest.snapshot
                != format!("snapshot-{}-{}.json", manifest.revision, manifest.digest)
            || manifest.digest.len() != 64
            || !manifest.digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("保存 manifest の形式が不正です".into());
        }
        let snapshot = read(&self.root.join(&manifest.snapshot), MAX_STATE_BYTES)?
            .ok_or("保存 manifest が参照するデータがありません。元データを保持しています")?;
        if digest(&snapshot) != manifest.digest {
            return Err("保存データのハッシュが一致しません".into());
        }
        let state: State = if v1 {
            let value: serde_json::Value =
                serde_json::from_slice(&snapshot).map_err(|_| "保存データのJSONが不正です")?;
            let state = migrate_v1(value)?;
            // Kept until the first schema-2 commit replaces the manifest; the
            // schema-1 snapshot it names is kept with it (see `collect`).
            if read(&self.root.join(V1_MANIFEST), 16 * 1024)?.is_none() {
                atomic_write(&self.root.join(V1_MANIFEST), &bytes)?;
            }
            state
        } else {
            serde_json::from_slice(&snapshot).map_err(|_| "保存データのJSONが不正です")?
        };
        if state.revision != manifest.revision {
            return Err("保存データの版が一致しません".into());
        }
        state.validate()?;
        for run in &state.runs {
            if let Some(artifact) = &run.artifact {
                self.artifact(artifact)?;
            }
        }
        Ok(state)
    }

    pub fn commit(&self, expected: u64, state: &State) -> Result<(), String> {
        state.validate()?;
        if self.load()?.revision != expected
            || state.revision != expected.checked_add(1).ok_or("保存版の上限です")?
        {
            return Err("保存版が更新されました。再接続してください".into());
        }
        let bytes = serde_json::to_vec(state).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_STATE_BYTES {
            return Err("保存容量の上限です。履歴を整理してください".into());
        }
        let hash = digest(&bytes);
        let snapshot = format!("snapshot-{}-{hash}.json", state.revision);
        // Each object and its directory entry are durable before the manifest
        // can refer to it. atomic_write also syncs the manifest's parent.
        atomic_write(&self.root.join(&snapshot), &bytes)?;
        let manifest = Manifest {
            schema_version: SCHEMA_VERSION,
            revision: state.revision,
            snapshot: snapshot.clone(),
            digest: hash,
        };
        atomic_write(
            &self.root.join("state.json"),
            &serde_json::to_vec(&manifest).map_err(|e| e.to_string())?,
        )?;
        // The new generation is durable: what follows only removes what it
        // no longer refers to, and the next commit tries again whatever
        // could not be removed now, so it cannot fail this commit.
        let _ = self.collect(&snapshot, state);
        Ok(())
    }

    fn collect(&self, current: &str, state: &State) -> Result<(), String> {
        // The manifest now names a schema-2 generation: the schema-1 copy and
        // its snapshot (removed below with the other old ones) have served.
        let v1 = self.root.join(V1_MANIFEST);
        if std::fs::symlink_metadata(&v1).is_ok_and(|m| m.is_file()) {
            std::fs::remove_file(&v1).map_err(|e| e.to_string())?;
        }
        for entry in std::fs::read_dir(&self.root).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with("snapshot-") && name.ends_with(".json") && name != current {
                std::fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
            }
        }
        let referenced: std::collections::HashSet<_> = state
            .runs
            .iter()
            .filter_map(|r| r.artifact.as_ref().map(|a| a.path.as_str()))
            .collect();
        for entry in std::fs::read_dir(self.root.join("artifacts")).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let relative = format!("artifacts/{}", entry.file_name().to_string_lossy());
            if !referenced.contains(relative.as_str())
                && entry.file_type().map_err(|e| e.to_string())?.is_file()
            {
                std::fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
            }
        }
        directory(&self.root.join("artifacts"), false)?
            .sync_all()
            .map_err(|e| e.to_string())?;
        let handoffs = self.root.join("handoffs");
        if handoffs.exists() {
            let dir = directory(&handoffs, false)?;
            for entry in std::fs::read_dir(&handoffs).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if !state
                    .runs
                    .iter()
                    .any(|r| name.starts_with(&format!("{}-", r.id)))
                    && entry.file_type().map_err(|e| e.to_string())?.is_file()
                {
                    std::fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
                }
            }
            dir.sync_all().map_err(|e| e.to_string())?;
        }
        // A deleted run's brief holds its context: it goes with it.
        let runs = self.root.join("runs");
        if std::fs::symlink_metadata(&runs).is_ok_and(|m| m.is_dir()) {
            for entry in std::fs::read_dir(&runs).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if !state.runs.iter().any(|r| r.id == name)
                    && entry.file_type().map_err(|e| e.to_string())?.is_dir()
                {
                    std::fs::remove_dir_all(entry.path()).map_err(|e| e.to_string())?;
                }
            }
        }
        // The areas agents wrote go last, and one that cannot be removed
        // does not keep the others.
        let mut left = None;
        // A deleted run's work area and its replies in a T0 area go with it.
        let known = |id: &str| state.runs.iter().any(|r| r.id == id);
        // T1 and T2 reply areas are per run. A T2 run's worktree is not
        // collected here: it lives under `worktrees/` and goes only through
        // `git worktree remove` (`agent::worktree`).
        for tier in ["t1", "t2"] {
            let areas = self.root.join("work").join(tier);
            if !std::fs::symlink_metadata(&areas).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            for entry in std::fs::read_dir(&areas).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if !entry.file_name().to_str().is_some_and(known)
                    && entry.file_type().map_err(|e| e.to_string())?.is_dir()
                    && let Err(e) = remove_agent_tree(&entry.path())
                {
                    left.get_or_insert(e.to_string());
                }
            }
        }
        let t0 = self.root.join("work").join("t0");
        if std::fs::symlink_metadata(&t0).is_ok_and(|m| m.is_dir()) {
            for area in std::fs::read_dir(&t0).map_err(|e| e.to_string())? {
                let area = area.map_err(|e| e.to_string())?;
                if !area.file_type().map_err(|e| e.to_string())?.is_dir() {
                    continue;
                }
                for entry in std::fs::read_dir(area.path()).map_err(|e| e.to_string())? {
                    let entry = entry.map_err(|e| e.to_string())?;
                    let name = entry.file_name();
                    let Some(id) = name
                        .to_str()
                        .and_then(|n| n.strip_prefix("reply-"))
                        .and_then(|n| n.strip_suffix(".json"))
                    else {
                        continue;
                    };
                    if !known(id)
                        && entry.file_type().map_err(|e| e.to_string())?.is_file()
                        && std::fs::remove_file(entry.path()).is_err()
                    {
                        make_writable(&area.path());
                        if let Err(e) = std::fs::remove_file(entry.path()) {
                            left.get_or_insert(e.to_string());
                        }
                    }
                }
            }
        }
        directory(&self.root, false)?
            .sync_all()
            .map_err(|e| e.to_string())?;
        left.map_or(Ok(()), Err)
    }

    pub fn write_artifact(
        &self,
        run_id: &str,
        title: &str,
        text: &str,
    ) -> Result<Artifact, String> {
        if !crate::model::valid_id(run_id)
            || text.trim().is_empty()
            || text.len() > MAX_CONTEXT_BYTES
        {
            return Err("成果物の識別子・内容・容量を確認してください".into());
        }
        let path = format!("artifacts/{run_id}.md");
        atomic_write(&self.root.join(&path), text.as_bytes())?;
        Ok(Artifact {
            path,
            title: title.chars().take(100).collect(),
            digest: digest(text.as_bytes()),
        })
    }

    pub fn artifact(&self, artifact: &Artifact) -> Result<String, String> {
        let Some(id) = artifact
            .path
            .strip_prefix("artifacts/")
            .and_then(|s| s.strip_suffix(".md"))
        else {
            return Err("成果物のパスが不正です".into());
        };
        if !crate::model::valid_id(id) {
            return Err("成果物の識別子が不正です".into());
        }
        let bytes = read(&self.root.join(&artifact.path), MAX_CONTEXT_BYTES)?
            .ok_or("成果物がありません")?;
        if digest(&bytes) != artifact.digest {
            return Err("成果物が保存時から変更されています".into());
        }
        String::from_utf8(bytes).map_err(|_| "成果物がUTF-8ではありません".into())
    }
}

/// Schema 1 → 2 (D14): the OpenAI model setting becomes the agent choice
/// (`claude`), each run's model is kept as `legacy_model`, and each run gets
/// the tier its kind maps to. Nothing else changes.
pub fn migrate_v1(mut value: serde_json::Value) -> Result<State, String> {
    use serde_json::{Value, json};
    let bad = |what: &str| {
        format!("保存形式 1 のデータを移行できません（{what}）。元のデータは変更していません")
    };
    // The schema-1 rules are checked before anything is dropped, so a
    // malformed value is never discarded into a valid-looking schema 2
    // (review #16).
    let v1_model = |model: &Value, allow_empty: bool| -> bool {
        model.as_str().is_some_and(|m| {
            (allow_empty && m.is_empty())
                || (!m.is_empty()
                    && m.len() <= 120
                    && m.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)))
        })
    };
    let object = value.as_object_mut().ok_or_else(|| bad("JSON の形"))?;
    if object.get("schema_version") != Some(&json!(1)) {
        return Err(bad("schema_version"));
    }
    object.insert("schema_version".into(), json!(SCHEMA_VERSION));
    let settings = object
        .get_mut("settings")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| bad("settings"))?;
    let model = settings
        .remove("model")
        .ok_or_else(|| bad("settings.model"))?;
    if !v1_model(&model, false) {
        return Err(bad("settings.model"));
    }
    settings.insert("agent".into(), json!(crate::model::AgentKind::Claude));
    for run in object
        .get_mut("runs")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| bad("runs"))?
    {
        let run = run.as_object_mut().ok_or_else(|| bad("runs"))?;
        let model = run.remove("model").ok_or_else(|| bad("run.model"))?;
        if !v1_model(&model, true) {
            return Err(bad("run.model"));
        }
        if let Some(model) = model.as_str().filter(|m| !m.is_empty()) {
            run.insert("legacy_model".into(), json!(model));
        }
        let kind: crate::model::RunKind =
            serde_json::from_value(run.get("kind").cloned().ok_or_else(|| bad("run.kind"))?)
                .map_err(|_| bad("run.kind"))?;
        if kind == crate::model::RunKind::Change {
            return Err(bad("run.kind"));
        }
        run.insert("tier".into(), json!(kind.tier()));
    }
    let state: State = serde_json::from_value(value).map_err(|_| bad("項目の形"))?;
    state.validate()?;
    Ok(state)
}

/// Removes a tree an agent wrote, which may hold directories it made
/// read-only: those are made writable (following no link) and the removal
/// tried once more.
fn remove_agent_tree(path: &Path) -> std::io::Result<()> {
    if std::fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    let mut dirs = vec![path.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        make_writable(&dir);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            dirs.extend(
                entries
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.path()),
            );
        }
    }
    std::fs::remove_dir_all(path)
}

/// Gives the owner full access to a directory (not a link to one).
fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::symlink_metadata(dir)
        && meta.is_dir()
    {
        let mode = meta.permissions().mode() | 0o700;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn durable_generation_rejects_corruption_and_stale_writers() {
        let temp = root();
        let store = Store::open(temp.path().canonicalize().unwrap()).unwrap();
        let mut state = State {
            revision: 1,
            ..State::default()
        };
        store.commit(0, &state).unwrap();
        assert_eq!(store.load().unwrap().revision, 1);
        assert!(store.commit(0, &state).is_err());
        let m: Manifest =
            serde_json::from_slice(&std::fs::read(temp.path().join("state.json")).unwrap())
                .unwrap();
        std::fs::write(temp.path().join(m.snapshot), b"{}").unwrap();
        assert!(store.load().is_err());
        state.revision = 2;
        assert!(store.commit(1, &state).is_err());
    }

    /// An agent's own area could hold a directory it made read-only; the
    /// cleanup after a durable commit used to fail the commit with it, and
    /// every later one the same way.
    #[test]
    fn a_work_area_the_agent_made_read_only_does_not_fail_the_commit() {
        use std::os::unix::fs::PermissionsExt;
        let temp = root();
        let base = temp.path().canonicalize().unwrap();
        let store = Store::open(base.clone()).unwrap();
        let locked = base.join("work/t1/run-gone/locked");
        let t0 = base.join("work/t0/area");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::create_dir_all(&t0).unwrap();
        std::fs::write(locked.join("file"), "x").unwrap();
        std::fs::write(t0.join("reply-run-gone.json"), "{}").unwrap();
        for dir in [&locked, &t0] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        let state = State {
            revision: 1,
            ..State::default()
        };
        let result = store.commit(0, &state);
        // A failed test must not leave a tree tempfile cannot remove.
        for dir in [&locked, &t0] {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
        }
        result.unwrap();
        assert!(!base.join("work/t1/run-gone").exists());
        assert!(!t0.join("reply-run-gone.json").exists());
    }

    /// An agent area that cannot be removed at all used to stop the
    /// cleanup before a deleted run's brief, which holds its context.
    #[test]
    fn an_area_that_cannot_be_removed_does_not_keep_a_deleted_runs_brief() {
        use std::os::unix::fs::PermissionsExt;
        let temp = root();
        let base = temp.path().canonicalize().unwrap();
        let store = Store::open(base.clone()).unwrap();
        let areas = base.join("work/t1");
        std::fs::create_dir_all(areas.join("run-gone")).unwrap();
        std::fs::create_dir_all(base.join("runs/run-gone")).unwrap();
        std::fs::write(base.join("runs/run-gone/brief.json"), "{}").unwrap();
        std::fs::set_permissions(&areas, std::fs::Permissions::from_mode(0o555)).unwrap();
        let state = State {
            revision: 1,
            ..State::default()
        };
        let result = store.commit(0, &state);
        let _ = std::fs::set_permissions(&areas, std::fs::Permissions::from_mode(0o755));
        result.unwrap();
        assert!(!base.join("runs/run-gone").exists());
    }

    #[test]
    fn manifest_cannot_follow_links_or_missing_objects() {
        let temp = root();
        let store = Store::open(temp.path().canonicalize().unwrap()).unwrap();
        std::fs::write(temp.path().join("other"), b"{}").unwrap();
        std::os::unix::fs::symlink(temp.path().join("other"), temp.path().join("state.json"))
            .unwrap();
        assert!(store.load().is_err());
        assert!(atomic_write(&temp.path().join("state.json"), b"{}").is_err());
    }

    /// Writes a schema-1 store (manifest + snapshot) as today's code did.
    fn write_v1(root: &Path) -> Vec<u8> {
        let snapshot = include_bytes!("../tests/fixtures/state-v1.json");
        let hash = digest(snapshot);
        let name = format!("snapshot-4-{hash}.json");
        std::fs::write(root.join(&name), snapshot).unwrap();
        let manifest = serde_json::to_vec(&Manifest {
            schema_version: 1,
            revision: 4,
            snapshot: name,
            digest: hash,
        })
        .unwrap();
        std::fs::write(root.join("state.json"), &manifest).unwrap();
        manifest
    }

    #[test]
    fn a_schema_1_store_is_migrated_on_load_and_its_manifest_kept_until_a_v2_commit() {
        use crate::model::{AgentKind, RunKind, Tier};
        let temp = root();
        let path = temp.path().canonicalize().unwrap();
        let store = Store::open(path.clone()).unwrap();
        let v1_manifest = write_v1(&path);
        let state = store.load().unwrap();
        assert_eq!(state.schema_version, SCHEMA_VERSION);
        assert_eq!(state.revision, 4);
        assert_eq!(state.settings.agent, AgentKind::Claude);
        assert!(state.settings.notifications);
        assert_eq!(state.runs.len(), 2);
        let chat = &state.runs[0];
        assert_eq!(chat.legacy_model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(chat.tier, Some(Tier::Converse));
        assert_eq!(chat.agent, None);
        assert_eq!(chat.input_tokens, Some(42));
        assert_eq!(chat.answer.as_deref(), Some("Here is your week."));
        assert_eq!(state.runs[1].kind, RunKind::Research);
        assert_eq!(state.runs[1].tier, Some(Tier::Produce));
        assert_eq!(state.runs[1].legacy_model.as_deref(), Some("gpt-5"));
        assert_eq!(state.messages.len(), 2);
        assert_eq!(state.memories[0].text, "Answer in Japanese");
        assert_eq!(state.receipts[0].request_id, "request-a");
        assert_eq!(state.next_id, 6);
        // Loading again is idempotent; the v1 manifest copy is the original.
        assert_eq!(store.load().unwrap().revision, 4);
        assert_eq!(std::fs::read(path.join(V1_MANIFEST)).unwrap(), v1_manifest);

        let mut next = state.clone();
        next.revision = 5;
        store.commit(4, &next).unwrap();
        assert!(!path.join(V1_MANIFEST).exists());
        let manifest: Manifest =
            serde_json::from_slice(&std::fs::read(path.join("state.json")).unwrap()).unwrap();
        assert_eq!(manifest.schema_version, SCHEMA_VERSION);
        let reloaded = store.load().unwrap();
        assert_eq!(reloaded.revision, 5);
        assert_eq!(reloaded.runs[0].legacy_model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(
            std::fs::read_dir(&path)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with("snapshot-"))
                .count(),
            1,
            "the schema-1 snapshot went with its manifest"
        );
    }

    /// Review #16: a malformed schema-1 value is refused before the
    /// migration drops it, and the schema-1 files stay as they were.
    #[test]
    fn a_malformed_v1_value_fails_the_load_and_keeps_the_v1_files() {
        let temp = root();
        let path = temp.path().canonicalize().unwrap();
        let store = Store::open(path.clone()).unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/state-v1.json")).unwrap();
        value["runs"][0]["model"] = serde_json::json!(5);
        let snapshot = serde_json::to_vec(&value).unwrap();
        let hash = digest(&snapshot);
        let name = format!("snapshot-4-{hash}.json");
        std::fs::write(path.join(&name), &snapshot).unwrap();
        let manifest = serde_json::to_vec(&Manifest {
            schema_version: 1,
            revision: 4,
            snapshot: name.clone(),
            digest: hash,
        })
        .unwrap();
        std::fs::write(path.join("state.json"), &manifest).unwrap();
        assert!(store.load().unwrap_err().contains("run.model"));
        assert_eq!(std::fs::read(path.join("state.json")).unwrap(), manifest);
        assert_eq!(std::fs::read(path.join(&name)).unwrap(), snapshot);
        assert!(!path.join(V1_MANIFEST).exists());
        for bad in [
            serde_json::json!(7),
            serde_json::json!(""),
            serde_json::json!("has space"),
        ] {
            let mut value: serde_json::Value =
                serde_json::from_slice(include_bytes!("../tests/fixtures/state-v1.json")).unwrap();
            value["settings"]["model"] = bad;
            assert!(migrate_v1(value).unwrap_err().contains("settings.model"));
        }
    }

    #[test]
    fn unknown_schemas_and_broken_v1_data_stay_visible_errors() {
        let temp = root();
        let path = temp.path().canonicalize().unwrap();
        let store = Store::open(path.clone()).unwrap();
        write_v1(&path);
        let mut manifest: Manifest =
            serde_json::from_slice(&std::fs::read(path.join("state.json")).unwrap()).unwrap();
        manifest.schema_version = 3;
        std::fs::write(
            path.join("state.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(store.load().is_err());
        let mut value: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/state-v1.json")).unwrap();
        value["settings"].as_object_mut().unwrap().remove("model");
        assert!(migrate_v1(value).is_err());
        let mut value: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/state-v1.json")).unwrap();
        value["runs"][0]["surprise"] = serde_json::json!(true);
        assert!(migrate_v1(value).is_err());
    }

    #[test]
    fn lease_and_private_permissions_are_enforced() {
        let temp = root();
        let path = temp.path().canonicalize().unwrap();
        let _store = Store::open(path.clone()).unwrap();
        let first = Lease::acquire(&path.join("service.lock")).unwrap().unwrap();
        assert!(
            Lease::acquire(&path.join("service.lock"))
                .unwrap()
                .is_none()
        );
        drop(first);
        assert!(
            Lease::acquire(&path.join("service.lock"))
                .unwrap()
                .is_some()
        );
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}
