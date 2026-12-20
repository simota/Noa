//! Codex's sandbox for a worker's shell commands denies loopback access,
//! and agy's (>= 1.5.10) denies reading `~/.config`; both let them write the
//! worker's directory.

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use noa_ipc::timeline::{IdKind, PostInput, valid_id};

use super::journal;

fn dir_above(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join(".noa"))
        .find(|dir| dir.is_dir())
        .map(|dir| dir.join("timeline"))
}

pub(crate) fn dirs(result: Option<&Path>, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [result, cwd]
        .into_iter()
        .flatten()
        .filter_map(dir_above)
        .collect();
    dirs.dedup();
    dirs
}

pub(crate) fn queue(dir: &Path, run: &str, post: &PostInput) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec(post)?;
    let name = format!("{run}.{:016x}", super::timeline::fnv1a64(&[&bytes]));
    let partial = dir.join(format!("{name}.{:08x}.tmp", rand::random::<u32>()));
    let path = dir.join(format!("{name}.json"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&partial, &path)?;
    Ok(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Queued {
    pub board: String,
    pub run: String,
    pub path: PathBuf,
}

fn run_of(path: &Path) -> Option<&str> {
    let (run, hash) = path
        .file_name()?
        .to_str()?
        .strip_suffix(".json")?
        .split_once('.')?;
    let hashed = hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    (hashed && valid_id(IdKind::Run, run)).then_some(run)
}

pub(crate) fn pending(workers: &[journal::Worker]) -> Vec<Queued> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for worker in workers.iter().filter(|worker| !worker.runs.is_empty()) {
        let result = worker.result.as_deref().map(Path::new);
        for dir in dirs(result, worker.cwd.as_deref().map(Path::new)) {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(registered) =
                    run_of(&path).and_then(|run| worker.runs.iter().find(|known| known.run == run))
                else {
                    continue;
                };
                let written = entry.metadata().and_then(|meta| meta.modified()).ok();
                if seen.insert(path.clone()) {
                    found.push((
                        written,
                        Queued {
                            board: registered.board.clone(),
                            run: registered.run.clone(),
                            path,
                        },
                    ));
                }
            }
        }
    }
    found.sort_by(|a, b| (a.0, &a.1.path).cmp(&(b.0, &b.1.path)));
    found.into_iter().map(|(_, queued)| queued).collect()
}

pub(crate) fn unpublished(root: &Path) -> Option<PathBuf> {
    std::fs::read_dir(root.join(".noa/timeline"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .is_some_and(|ext| ext == "json" || ext == "refused")
        })
}

pub(crate) fn set_aside(path: &Path) -> io::Result<PathBuf> {
    let refused = path.with_extension("refused");
    std::fs::rename(path, &refused)?;
    Ok(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOARD: &str = "bd-0123456789abcdef";
    const RUN: &str = "rn-0123456789abcdef";
    const OTHER_RUN: &str = "rn-fedcba9876543210";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("noa-spool-{:016x}", rand::random::<u64>()));
            std::fs::create_dir_all(dir.join(".noa")).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn post(title: &str) -> PostInput {
        serde_json::from_value(serde_json::json!({
            "schemaVersion": 1,
            "kind": "summary",
            "title": title,
            "summary": "done",
            "outcome": "succeeded",
            "sourceRef": { "namespace": "worker", "sessionId": RUN, "eventId": "summary" },
        }))
        .unwrap()
    }

    fn worker(cwd: &Path, run: &str) -> journal::Worker {
        journal::Worker {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            runs: vec![journal::Run {
                board: BOARD.to_string(),
                run: run.to_string(),
            }],
            ..journal::Worker::default()
        }
    }

    #[test]
    fn a_post_queued_below_the_workers_cwd_is_pending_for_its_orchestrator() {
        let dir = TempDir::new();
        let below = dir.0.join("crates/deep");
        std::fs::create_dir_all(&below).unwrap();
        let spool = dirs(None, Some(&below)).remove(0);
        let path = queue(&spool, RUN, &post("one")).unwrap();
        assert_eq!(queue(&spool, RUN, &post("one")).unwrap(), path);
        assert_eq!(
            pending(&[worker(&dir.0, RUN)]),
            [Queued {
                board: BOARD.to_string(),
                run: RUN.to_string(),
                path,
            }]
        );
    }

    #[test]
    fn a_workers_result_file_names_its_queue_from_another_cwd() {
        let dir = TempDir::new();
        let elsewhere = TempDir::new();
        let result = dir.0.join(".noa/tasks/runs/r1/result.md");
        let spool = dirs(Some(&result), Some(&elsewhere.0)).remove(0);
        assert_eq!(spool, dir.0.join(".noa/timeline"));
    }

    #[test]
    fn only_runs_registered_for_the_worker_are_pending() {
        let dir = TempDir::new();
        let spool = dirs(None, Some(&dir.0)).remove(0);
        queue(&spool, RUN, &post("one")).unwrap();
        std::fs::write(spool.join(format!("{OTHER_RUN}.json")), "{}").unwrap();
        std::fs::write(spool.join("../../x.json"), "{}").unwrap();
        assert_eq!(pending(&[worker(&dir.0, OTHER_RUN)]), []);
        let workers = [worker(&dir.0, RUN), worker(&dir.0, RUN)];
        assert_eq!(pending(&workers).len(), 1);
    }

    #[test]
    fn a_post_set_aside_is_no_longer_pending() {
        let dir = TempDir::new();
        let spool = dirs(None, Some(&dir.0)).remove(0);
        let path = queue(&spool, RUN, &post("one")).unwrap();
        let refused = set_aside(&path).unwrap();
        assert!(refused.is_file());
        assert_eq!(pending(&[worker(&dir.0, RUN)]), []);
    }

    #[test]
    fn a_directory_without_noas_folder_has_no_queue() {
        let dir = TempDir::new();
        std::fs::remove_dir(dir.0.join(".noa")).unwrap();
        assert_eq!(dirs(None, Some(&dir.0)), Vec::<PathBuf>::new());
    }
}
