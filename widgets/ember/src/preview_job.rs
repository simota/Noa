//! A bounded service-side worker for read-only worktree previews. The actor
//! keeps ownership of the state and revalidates a run before releasing its
//! result; neither Git nor a client's slow socket can block cancel or tick.

use std::cell::Cell;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use crate::model::{PROTOCOL_VERSION, Response, Run, RunKind};

pub(crate) struct PreviewJob {
    run: Run,
    ready: Receiver<Result<String, String>>,
    response: Sender<Response>,
    sent: Cell<bool>,
    finished: Receiver<()>,
}

impl PreviewJob {
    pub(crate) fn run_id(&self) -> &str {
        &self.run.id
    }

    /// The service limits the number of jobs before calling this. Only a
    /// cloned run and a path go to the reader, never the writer's Store.
    pub(crate) fn start(store: PathBuf, run: Run, stream: UnixStream) -> Self {
        Self::with_reader(run, stream, move |run| {
            crate::agent::change_preview::preview(&store, run)
        })
    }

    fn with_reader(
        run: Run,
        mut stream: UnixStream,
        read: impl FnOnce(&Run) -> Result<String, String> + Send + 'static,
    ) -> Self {
        let (ready_tx, ready) = mpsc::channel();
        let (response, response_rx) = mpsc::channel::<Response>();
        let (finished_tx, finished) = mpsc::channel();
        let input = run.clone();
        // If a worker cannot start, the channels and socket are closed with
        // the rejected closure; poll removes the job and the client sees a
        // failed read, never an uncertain mutation or a stuck capacity slot.
        let _ = std::thread::Builder::new()
            .name("ember-change-preview".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&input)))
                        .unwrap_or_else(|_| {
                            Err("差分の読込処理が終了しました。もう一度開いてください".into())
                        });
                if ready_tx.send(result).is_err() {
                    return;
                }
                // Dropping the actor/job disconnects this channel and ends
                // the worker, including during Noa's shutdown.
                let Ok(response) = response_rx.recv() else {
                    return;
                };
                if let Ok(bytes) = serde_json::to_vec(&response)
                    && stream
                        .set_write_timeout(Some(Duration::from_secs(5)))
                        .is_ok()
                {
                    let _ = stream.write_all(&bytes);
                }
                let _ = finished_tx.send(());
            });
        Self {
            run,
            ready,
            response,
            sent: Cell::new(false),
            finished,
        }
    }

    /// Returns immediately. `true` releases a worker slot only after the
    /// worker (including its socket write) has ended. The service supplies
    /// the current run so a deleted or retargeted run never releases text.
    pub(crate) fn poll(&self, current: Option<&Run>) -> bool {
        if !self.sent.get() {
            match self.ready.try_recv() {
                Ok(result) => {
                    let result = if current.is_some_and(|run| self.same_run(run)) {
                        result
                    } else {
                        Err("依頼が削除されたか、状態・worktree の記録が変わったため差分を表示していません。現在の依頼を確認してください".into())
                    };
                    let (text, error) = match result {
                        Ok(text) => (Some(text), None),
                        Err(error) => (None, Some(error)),
                    };
                    let _ = self.response.send(Response {
                        protocol_version: PROTOCOL_VERSION,
                        accepted_revision: None,
                        view: None,
                        text,
                        error,
                        outcome_unknown: false,
                    });
                    self.sent.set(true);
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => return true,
            }
        }
        match self.finished.try_recv() {
            Ok(()) | Err(TryRecvError::Disconnected) => true,
            Err(TryRecvError::Empty) => false,
        }
    }

    fn same_run(&self, current: &Run) -> bool {
        current.id == self.run.id
            && current.kind == RunKind::Change
            && current.status.terminal()
            && !current.held
            && current.scope == self.run.scope
            && current.worktree == self.run.worktree
            && current.worktree_base == self.run.worktree_base
            && current.repository == self.run.repository
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::Instant;

    use crate::model::{RepositoryId, RunStatus, Scope};

    fn run() -> Run {
        Run {
            id: "run-1".into(),
            kind: RunKind::Change,
            status: RunStatus::Completed,
            scope: Scope::Project {
                root: "/project".into(),
            },
            worktree: Some("/ember/worktrees/0000000000000000/run-1".into()),
            worktree_base: Some("a".repeat(40)),
            repository: Some(RepositoryId {
                top: "/project".into(),
                common_dir: "/project/.git".into(),
                subdir: String::new(),
            }),
            ..Run::default()
        }
    }

    fn stream_pair() -> (UnixStream, UnixStream) {
        let (client, server) = UnixStream::pair().unwrap();
        // macOS can reject socket options after the peer closes. Set the
        // read bound while both ends are held, before starting the worker.
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        (client, server)
    }

    fn finish(job: &PreviewJob, current: Option<&Run>, mut client: UnixStream) -> Response {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !job.poll(current) {
            assert!(Instant::now() < deadline, "preview worker did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn polling_does_not_wait_for_a_slow_reader() {
        let run = run();
        let (client, server) = stream_pair();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let job = PreviewJob::with_reader(run.clone(), server, move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok("actual diff".into())
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let before = Instant::now();
        assert!(!job.poll(Some(&run)));
        assert!(before.elapsed() < Duration::from_millis(250));
        release_tx.send(()).unwrap();
        let response = finish(&job, Some(&run), client);
        assert_eq!(response.text.as_deref(), Some("actual diff"));
        assert_eq!(response.protocol_version, PROTOCOL_VERSION);
        assert!(!response.outcome_unknown);
        assert!(response.accepted_revision.is_none());
        assert!(response.view.is_none());
        assert!(response.error.is_none());
    }

    #[test]
    fn a_deleted_run_cannot_release_a_finished_preview() {
        let (client, server) = stream_pair();
        let job = PreviewJob::with_reader(run(), server, |_| Ok("deleted private content".into()));
        let response = finish(&job, None, client);
        assert!(response.text.is_none());
        assert!(response.error.unwrap().contains("削除"));
        assert!(!response.outcome_unknown);
    }

    #[test]
    fn changed_status_and_worktree_records_cannot_release_text() {
        let original = run();
        let mut variants = Vec::new();
        let mut changed = original.clone();
        changed.held = true;
        variants.push(changed);
        let mut changed = original.clone();
        changed.status = RunStatus::Running;
        variants.push(changed);
        let mut changed = original.clone();
        changed.worktree_base = Some("b".repeat(40));
        variants.push(changed);
        let mut changed = original.clone();
        changed.worktree = Some("/another/worktree".into());
        variants.push(changed);
        let mut changed = original.clone();
        changed.repository.as_mut().unwrap().common_dir = "/other/.git".into();
        variants.push(changed);
        let mut changed = original.clone();
        changed.scope = Scope::Global;
        variants.push(changed);
        for changed in variants {
            let (client, server) = stream_pair();
            let job = PreviewJob::with_reader(original.clone(), server, |_| Ok("private".into()));
            let response = finish(&job, Some(&changed), client);
            assert!(response.text.is_none());
            assert!(response.error.is_some());
            assert!(!response.outcome_unknown);
        }
    }

    #[test]
    fn a_read_failure_is_a_normal_error_not_an_uncertain_mutation() {
        let run = run();
        let (client, server) = stream_pair();
        let job =
            PreviewJob::with_reader(run.clone(), server, |_| Err("worktree がありません".into()));
        let response = finish(&job, Some(&run), client);
        assert_eq!(response.error.as_deref(), Some("worktree がありません"));
        assert!(response.text.is_none());
        assert!(!response.outcome_unknown);
    }

    #[test]
    fn a_disconnected_worker_releases_its_slot() {
        let (ready_tx, ready) = mpsc::channel();
        let (response, _response_rx) = mpsc::channel();
        let (_finished_tx, finished) = mpsc::channel();
        let job = PreviewJob {
            run: run(),
            ready,
            response,
            sent: Cell::new(false),
            finished,
        };
        drop(ready_tx);
        assert!(job.poll(None));
    }

    #[test]
    fn dropping_the_job_closes_a_worker_waiting_for_actor_approval() {
        let (mut client, server) = stream_pair();
        let job = PreviewJob::with_reader(run(), server, |_| Ok("unused diff".into()));
        let _ = job.ready.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(job);
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        assert!(bytes.is_empty());
    }
}
