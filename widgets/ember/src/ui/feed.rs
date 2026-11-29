//! Socket requests, file previews and helper launches stay off the native UI loop.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use ember::client::{Client, ClientError};
use ember::model::{Attachment, Command, Scope, View};
use ember::reuse::{PreparedReuse, ReuseMode};

pub(super) enum Job {
    Command {
        request_id: String,
        intent: Command,
    },
    PreviewFile {
        request_id: String,
        path: String,
        scope: Scope,
    },
    Artifact {
        request_id: String,
        run_id: String,
        title: String,
    },
    PrepareReuse {
        request_id: String,
        run_id: String,
        mode: ReuseMode,
    },
    ChangePreview {
        request_id: String,
        run_id: String,
    },
    Project(String),
    PrepareHandoff {
        request_id: String,
        run_id: String,
    },
    FocusRun(String),
    OpenHandoff(PathBuf),
    Export {
        request_id: String,
    },
    Reconnect,
    Close,
}

pub(super) struct HandoffPreview {
    pub path: PathBuf,
    pub title: String,
    pub objective: String,
    pub repo: PathBuf,
}

pub(super) enum Update {
    Connected(View),
    View(View),
    Disconnected(String),
    Command {
        request_id: String,
        result: Result<View, ClientError>,
    },
    Attachment {
        request_id: String,
        scope: Scope,
        result: Result<Attachment, String>,
    },
    Text {
        request_id: String,
        title: String,
        result: Result<String, String>,
    },
    Reuse {
        request_id: String,
        result: Result<PreparedReuse, String>,
    },
    ChangePreview {
        request_id: String,
        result: Result<String, String>,
    },
    Project {
        initial: bool,
        result: Result<Scope, String>,
    },
    Handoff {
        request_id: String,
        result: Result<HandoffPreview, String>,
    },
    Focus(Result<(), String>),
    HandoffOpened(Result<(), String>),
}

pub(super) struct Feed {
    jobs: Sender<Job>,
    updates: Receiver<Update>,
}

#[derive(Default)]
struct DiffWorker {
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DiffWorker {
    fn start(
        &mut self,
        request_id: String,
        read: impl FnOnce() -> Result<String, String> + Send + 'static,
        sender: Sender<Update>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<(), String> {
        if self
            .handle
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            return Err("差分の読み取りが進行中です。完了後にもう一度開いてください。".into());
        }
        if let Some(worker) = self.handle.take() {
            let _ = worker.join();
        }
        self.handle = Some(std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
                .unwrap_or_else(|_| {
                    Err("差分の読み取りが中断されました。もう一度確認してください。".into())
                });
            let _ = sender.send(Update::ChangePreview { request_id, result });
            wake();
        }));
        Ok(())
    }
}

impl Feed {
    #[cfg(test)]
    pub(super) fn fixture() -> (Self, Receiver<Job>) {
        let (jobs, receiver) = mpsc::channel();
        let (_sender, updates) = mpsc::channel();
        (Self { jobs, updates }, receiver)
    }

    pub fn start(
        root: PathBuf,
        executable: PathBuf,
        repository: Option<PathBuf>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (jobs, receiver) = mpsc::channel();
        let (sender, updates) = mpsc::channel();
        std::thread::spawn(move || {
            let notify = |update| {
                let _ = sender.send(update);
                wake();
            };
            if let Some(repository) = repository {
                notify(Update::Project {
                    initial: true,
                    result: project(&repository),
                });
            }
            let mut client = match Client::connect_or_start(root.clone(), &executable) {
                Ok(client) => match client.view() {
                    Ok(view) => {
                        notify(Update::Connected(view));
                        Some(client)
                    }
                    Err(error) => {
                        notify(Update::Disconnected(error));
                        None
                    }
                },
                Err(error) => {
                    notify(Update::Disconnected(error));
                    None
                }
            };
            let mut prepared = None;
            let mut last_revision = None;
            let mut diff_worker = DiffWorker::default();
            loop {
                match receiver.recv_timeout(Duration::from_millis(900)) {
                    Ok(Job::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(Job::Reconnect) => {
                        match Client::connect_or_start(root.clone(), &executable) {
                            Ok(next) => match next.view() {
                                Ok(view) => {
                                    last_revision = Some(seen(&view));
                                    client = Some(next);
                                    notify(Update::Connected(view));
                                }
                                Err(error) => notify(Update::Disconnected(error)),
                            },
                            Err(error) => notify(Update::Disconnected(error)),
                        }
                    }
                    Ok(Job::Command { request_id, intent }) => {
                        let result = client
                            .as_ref()
                            .ok_or_else(|| ClientError {
                                message: disconnected(),
                                outcome_unknown: false,
                            })
                            .and_then(|client| client.request_checked(&request_id, intent));
                        if let Ok(view) = &result {
                            last_revision = Some(seen(view));
                        }
                        notify(Update::Command { request_id, result });
                    }
                    Ok(Job::PreviewFile {
                        request_id,
                        path,
                        scope,
                    }) => {
                        let result = ember::context::preview_file(&path, &scope);
                        notify(Update::Attachment {
                            request_id,
                            scope,
                            result,
                        });
                    }
                    Ok(Job::Artifact {
                        request_id,
                        run_id,
                        title,
                    }) => {
                        let result = client
                            .as_ref()
                            .ok_or_else(disconnected)
                            .and_then(|client| client.artifact(&run_id));
                        notify(Update::Text {
                            request_id,
                            title,
                            result,
                        });
                    }
                    Ok(Job::PrepareReuse {
                        request_id,
                        run_id,
                        mode,
                    }) => {
                        let result = client
                            .as_ref()
                            .ok_or_else(disconnected)
                            .and_then(|client| client.prepare_reuse(&run_id, mode));
                        notify(Update::Reuse { request_id, result });
                    }
                    Ok(Job::ChangePreview { request_id, run_id }) => {
                        // A bounded independent connection keeps expensive Git
                        // reads from queuing ahead of cancel, send and refresh.
                        let client = client.clone();
                        if let Err(error) = diff_worker.start(
                            request_id.clone(),
                            move || {
                                client
                                    .as_ref()
                                    .ok_or_else(disconnected)
                                    .and_then(|client| client.change_preview(&run_id))
                            },
                            sender.clone(),
                            wake.clone(),
                        ) {
                            notify(Update::ChangePreview {
                                request_id,
                                result: Err(error),
                            });
                        }
                    }
                    Ok(Job::Project(path)) => notify(Update::Project {
                        initial: false,
                        result: project(Path::new(&path)),
                    }),
                    Ok(Job::PrepareHandoff { request_id, run_id }) => {
                        prepared = None;
                        let result = client
                            .as_ref()
                            .ok_or_else(disconnected)
                            .and_then(|client| client.prepare_handoff(&run_id));
                        match result {
                            Ok(value) => {
                                let preview = HandoffPreview {
                                    path: value.path.clone(),
                                    title: value.title.clone(),
                                    objective: value.objective.clone(),
                                    repo: value.repo.clone(),
                                };
                                prepared = Some(value);
                                notify(Update::Handoff {
                                    request_id,
                                    result: Ok(preview),
                                });
                            }
                            Err(error) => notify(Update::Handoff {
                                request_id,
                                result: Err(error),
                            }),
                        }
                    }
                    Ok(Job::FocusRun(run_id)) => {
                        let result = client
                            .as_ref()
                            .ok_or_else(disconnected)
                            .and_then(|client| client.focus_run(&run_id));
                        notify(Update::Focus(result));
                    }
                    Ok(Job::OpenHandoff(expected)) => {
                        let result = prepared
                            .as_ref()
                            .filter(|value| value.path == expected)
                            .ok_or_else(|| {
                                "引継ぎの内容が変わりました。もう一度準備してください".to_string()
                            })
                            .and_then(ember::handoff::open);
                        notify(Update::HandoffOpened(result));
                    }
                    Ok(Job::Export { request_id }) => {
                        let result = client
                            .as_ref()
                            .ok_or_else(disconnected)
                            .and_then(Client::export);
                        notify(Update::Text {
                            request_id,
                            title: "エンバーの保存データ（コピーできます）".into(),
                            result,
                        });
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(current) = &client {
                            match current.view() {
                                Ok(view) if changed(&last_revision, &view) => {
                                    last_revision = Some(seen(&view));
                                    notify(Update::View(view));
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    client = None;
                                    notify(Update::Disconnected(error));
                                }
                            }
                        }
                    }
                }
            }
        });
        Self { jobs, updates }
    }

    pub fn send(&self, job: Job) -> Result<(), String> {
        self.jobs.send(job).map_err(|_| disconnected())
    }

    pub fn drain(&self) -> Vec<Update> {
        self.updates.try_iter().collect()
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        // Detaching this view does not stop a service-owned request.
        let _ = self.jobs.send(Job::Close);
    }
}

fn disconnected() -> String {
    "エンバーのサービスに接続できません。再接続してください".into()
}

fn project(path: &Path) -> Result<Scope, String> {
    let root = path
        .canonicalize()
        .map_err(|error| format!("プロジェクトを開けません: {error}"))?;
    if !root.is_dir() {
        return Err("プロジェクトにはフォルダーを指定してください".into());
    }
    let root = root
        .to_str()
        .ok_or("プロジェクトのパスはUTF-8で指定してください")?
        .to_owned();
    let scope = Scope::Project { root };
    scope.validate()?;
    Ok(scope)
}

/// What a polled view is compared by: the store revision, and the
/// readiness and the focusable panes, which change in the background
/// without a store commit
/// (review #9).
type Seen = (u64, ember::model::Readiness, Vec<String>);

fn seen(view: &View) -> Seen {
    (
        view.state.revision,
        view.readiness.clone(),
        view.focusable_runs.clone(),
    )
}

fn changed(last: &Option<Seen>, view: &View) -> bool {
    last.as_ref() != Some(&seen(view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember::model::{NoaStatus, Readiness};

    #[test]
    fn closing_a_held_pane_refreshes_the_pane_button_without_a_commit() {
        let mut view = View {
            focusable_runs: vec!["run-1".into()],
            ..Default::default()
        };
        let last = Some(seen(&view));
        assert!(!changed(&last, &view));
        view.focusable_runs.clear();
        assert!(
            changed(&last, &view),
            "same revision, pane no longer focusable"
        );
    }

    #[test]
    fn a_readiness_change_without_a_commit_reaches_the_ui() {
        let mut view = View::default();
        let last = Some(seen(&view));
        assert!(!changed(&last, &view));
        view.readiness = Readiness::ready();
        assert!(
            changed(&last, &view),
            "Checking → Ready at the same revision"
        );
        assert_eq!(view.readiness.noa, NoaStatus::Ready);
        view.state.revision += 1;
        assert!(changed(&Some(seen(&View::default())), &view));
    }

    #[test]
    fn a_slow_diff_does_not_queue_ahead_of_cancel_reconnect_or_send() {
        use ember::model::{PROTOCOL_VERSION, Request, Response};
        use std::io::{Read, Write};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        fn next_response(feed: &Feed) -> Update {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .expect("timed out waiting for a feed response");
                match feed
                    .updates
                    .recv_timeout(remaining)
                    .expect("feed did not respond before the deadline")
                {
                    // Polling may run before the test gets scheduled again.
                    Update::View(_) => continue,
                    update => return update,
                }
            }
        }

        fn reply(mut stream: UnixStream, text: Option<String>) {
            let response = Response {
                protocol_version: PROTOCOL_VERSION,
                accepted_revision: Some(1),
                view: Some(View {
                    readiness: Readiness::ready(),
                    ..Default::default()
                }),
                text,
                error: None,
                outcome_unknown: false,
            };
            stream
                .write_all(&serde_json::to_vec(&response).unwrap())
                .unwrap();
        }

        struct Finish {
            release: Option<Sender<()>>,
            stop: Arc<AtomicBool>,
        }
        impl Drop for Finish {
            fn drop(&mut self) {
                if let Some(release) = self.release.take() {
                    let _ = release.send(());
                }
                self.stop.store(true, Ordering::Release);
            }
        }

        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let socket = ember::client::socket_path(&root).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let (started, started_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let mut finish = Finish {
            release: Some(release),
            stop,
        };
        let server = std::thread::spawn(move || {
            let mut release = Some(release_rx);
            let mut workers = Vec::new();
            while !stopping.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // macOS inherits the listener's nonblocking mode.
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut bytes = Vec::new();
                        stream.read_to_end(&mut bytes).unwrap();
                        let request: Request = serde_json::from_slice(&bytes).unwrap();
                        if matches!(request, Request::ChangePreview { .. }) {
                            started.send(()).unwrap();
                            let release = release.take().expect("one preview worker per feed");
                            workers.push(std::thread::spawn(move || {
                                release.recv().expect("diff is explicitly released");
                                reply(stream, Some("diff is ready".into()));
                            }));
                        } else {
                            reply(stream, None);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            }
            for worker in workers {
                worker.join().unwrap();
            }
        });
        let feed = Feed::start(root, PathBuf::from("/not-used"), None, Arc::new(|| {}));
        assert!(matches!(next_response(&feed), Update::Connected(_)));
        feed.send(Job::ChangePreview {
            request_id: "diff-1".into(),
            run_id: "run-1".into(),
        })
        .unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for (id, command) in [
            (
                "cancel",
                Command::CancelRun {
                    run_id: "run-2".into(),
                },
            ),
            (
                "send",
                Command::Send {
                    text: "another task".into(),
                    scope: Scope::Global,
                    attachments: vec![],
                },
            ),
        ] {
            feed.send(Job::Command {
                request_id: id.into(),
                intent: command,
            })
            .unwrap();
            assert!(
                matches!(next_response(&feed), Update::Command { request_id, result: Ok(_)} if request_id == id)
            );
        }
        feed.send(Job::Reconnect).unwrap();
        assert!(matches!(next_response(&feed), Update::Connected(_)));
        feed.send(Job::ChangePreview {
            request_id: "diff-2".into(),
            run_id: "run-2".into(),
        })
        .unwrap();
        assert!(
            matches!(next_response(&feed), Update::ChangePreview { request_id, result: Err(_) } if request_id == "diff-2")
        );
        assert!(
            started_rx.try_recv().is_err(),
            "a second preview was not sent"
        );
        finish.release.take().unwrap().send(()).unwrap();
        assert!(
            matches!(next_response(&feed), Update::ChangePreview { request_id, result: Ok(_) } if request_id == "diff-1")
        );
        drop(feed);
        drop(finish);
        server.join().unwrap();
        std::fs::remove_file(socket).unwrap();
    }

    #[test]
    fn preview_worker_is_nonblocking_bounded_and_reusable_without_a_socket() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;

        let mut worker = DiffWorker::default();
        let (sender, updates) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let wake_count = Arc::new(AtomicUsize::new(0));
        let woke = wake_count.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            woke.fetch_add(1, Ordering::Relaxed);
        });
        worker
            .start(
                "first".into(),
                move || {
                    released
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|e| e.to_string())?;
                    Ok("first diff".into())
                },
                sender.clone(),
                wake.clone(),
            )
            .unwrap();
        assert!(
            worker
                .start(
                    "second".into(),
                    || panic!("a busy reader must not run"),
                    sender.clone(),
                    wake.clone()
                )
                .is_err()
        );
        // Ordinary feed work can produce its update before the held read.
        sender.send(Update::Connected(View::default())).unwrap();
        assert!(matches!(
            updates.recv_timeout(Duration::from_secs(1)).unwrap(),
            Update::Connected(_)
        ));
        assert!(updates.try_recv().is_err());
        release.send(()).unwrap();
        assert!(
            matches!(updates.recv_timeout(Duration::from_secs(2)).unwrap(), Update::ChangePreview { request_id, result: Ok(text) } if request_id == "first" && text == "first diff")
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !worker.handle.as_ref().unwrap().is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(wake_count.load(Ordering::Relaxed), 1);
        worker
            .start("third".into(), || Err("read failed".into()), sender, wake)
            .unwrap();
        assert!(
            matches!(updates.recv_timeout(Duration::from_secs(2)).unwrap(), Update::ChangePreview { request_id, result: Err(error) } if request_id == "third" && error == "read failed")
        );
        worker.handle.take().unwrap().join().unwrap();
        assert_eq!(wake_count.load(Ordering::Relaxed), 2);
    }
}
