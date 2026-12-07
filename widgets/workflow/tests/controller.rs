//! Exercise the shared controller through real Unix sockets and a local Git
//! repository. The existing unknown-cost gate prevents agent dispatch, so the
//! tests need neither a running Noa instance nor an authenticated agent CLI.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};

use workflow::adapters::git;
use workflow::client::Client;
use workflow::command::{
    COMMAND_SCHEMA_VERSION, CommandErrorCode, CommandReceipt, CommandRequest, CommandStatus,
};
use workflow::model::WorkflowDefinition;
use workflow::runner::{Channel, Intent, View};
use workflow::service::{PROTOCOL_VERSION, Request, Response, Server};
use workflow::store::Store;

struct Fixture {
    _directory: tempfile::TempDir,
    repository: PathBuf,
    root: PathBuf,
    socket: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        let repository = base.join("repo");
        std::fs::create_dir(&repository).unwrap();
        git::command(&repository, &["init", "-q"]).unwrap();
        git::command(
            &repository,
            &["config", "user.name", "Workflow Controller Test"],
        )
        .unwrap();
        git::command(
            &repository,
            &[
                "config",
                "user.email",
                "workflow-controller@example.invalid",
            ],
        )
        .unwrap();
        std::fs::write(repository.join("README.md"), "fixture\n").unwrap();
        git::command(&repository, &["add", "README.md"]).unwrap();
        git::command(&repository, &["commit", "-qm", "fixture"]).unwrap();
        let root = base.join("state");
        let mut definition = WorkflowDefinition::standard();
        definition.limits.max_cost_microusd = Some(1);
        definition.limits.allow_unknown_cost = false;
        for node in &mut definition.nodes {
            if node.kind.uses_agent() {
                node.agent.provider = "codex".into();
            }
        }
        assert!(definition.validate().is_empty());
        Store::open(root.clone())
            .unwrap()
            .save(0, &definition, None)
            .unwrap();
        Self {
            _directory: directory,
            repository,
            root,
            socket: base.join("control.sock"),
        }
    }

    fn channel(&self) -> Channel {
        Channel::open_in(self.repository.clone(), self.root.clone(), || {}).unwrap()
    }

    fn start(&self, channel: &Channel) -> (Server, Client) {
        let server = Server::start_at(channel.clone(), self.socket.clone()).unwrap();
        (server, Client::at(self.socket.clone()))
    }
}

fn request(view: &View, request_id: &str, intent: Intent) -> CommandRequest {
    CommandRequest {
        schema_version: COMMAND_SCHEMA_VERSION,
        request_id: request_id.into(),
        expected_version: view.version,
        expected_run_id: view.run.as_ref().map(|run| run.id.clone()),
        expected_planning_id: view.planning.as_ref().map(|planning| planning.id.clone()),
        intent,
    }
}

fn await_receipt(client: &Client, id: &str) -> CommandReceipt {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(receipt) = client.receipt(id).unwrap()
            && receipt.status != CommandStatus::Dispatching
        {
            return receipt;
        }
        assert!(Instant::now() < deadline, "receipt {id} did not settle");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn concurrent_clients_share_one_controller_and_only_one_stale_edit_commits() {
    let fixture = Fixture::new();
    let channel = fixture.channel();
    let (server, client) = fixture.start(&channel);
    let before = client.status().unwrap();
    assert!(before.can_control);
    let barrier = Arc::new(Barrier::new(3));
    let outcomes = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for name in ["First client", "Second client"] {
            let client = Client::at(fixture.socket.clone());
            let mut definition = before.definition.clone();
            definition.name = name.into();
            let command = request(
                &before,
                if name == "First client" {
                    "first-edit"
                } else {
                    "second-edit"
                },
                Intent::Save {
                    definition,
                    expected_version: before.version,
                },
            );
            let barrier = Arc::clone(&barrier);
            handles.push(scope.spawn(move || {
                barrier.wait();
                (name, client.submit(command))
            }));
        }
        barrier.wait();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    let winners = outcomes
        .iter()
        .filter(|(_, result)| result.is_ok())
        .collect::<Vec<_>>();
    assert_eq!(
        winners.len(),
        1,
        "both edits must be checked inside the runner queue"
    );
    let refused = outcomes
        .iter()
        .find_map(|(_, result)| result.as_ref().err())
        .unwrap();
    assert_eq!(refused.code, CommandErrorCode::Conflict);
    let after = client.status().unwrap();
    assert!(after.can_control);
    assert_eq!(after.definition.name, winners[0].0);
    let other = Client::at(fixture.socket.clone());
    assert_eq!(other.status().unwrap().definition, after.definition);
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();
}

#[test]
fn a_full_command_queue_preserves_status_receipts_and_admission_errors() {
    let fixture = Fixture::new();
    let save = |view: &View, id: &str| {
        request(
            view,
            id,
            Intent::Save {
                definition: view.definition.clone(),
                expected_version: view.version,
            },
        )
    };
    let stalled = Arc::new(AtomicBool::new(false));
    let stall_worker = Arc::clone(&stalled);
    let (entered, paused) = mpsc::channel();
    let (release, resume) = mpsc::channel::<()>();
    let resume = Mutex::new(resume);
    let channel = Channel::open_in(
        fixture.repository.clone(),
        fixture.root.clone(),
        move || {
            if stall_worker.swap(false, Ordering::AcqRel) {
                let _ = entered.send(());
                // Dropping release also unblocks the worker if the test fails.
                let _ = resume.lock().unwrap().recv();
            }
        },
    )
    .unwrap();
    let (server, client) = fixture.start(&channel);
    let before = client.status().unwrap();
    let accepted = save(&before, "accepted-before-overload");
    let receipt = client.submit(accepted.clone()).unwrap();
    let before = client.status().unwrap();
    stalled.store(true, Ordering::Release);
    channel
        .act(Intent::Save {
            definition: before.definition.clone(),
            expected_version: before.version,
        })
        .unwrap();
    paused.recv_timeout(Duration::from_secs(5)).unwrap();
    let before = channel.snapshot().unwrap();

    let mut pending = Vec::new();
    let mut full = None;
    for index in 0..64 {
        let command = save(&before, &format!("queued-{index}"));
        match channel.submit(command) {
            Ok(receiver) => pending.push(receiver),
            Err(error) => {
                full = Some(error);
                break;
            }
        }
    }
    let refused = client.submit(save(&before, "overloaded"));
    let status = client.status();
    let saved_receipt = client.receipt(&accepted.request_id);
    let refused_receipt = client.receipt("overloaded");

    // Use the wire directly: a typed client rejects this schema locally.
    // Invalid input must remain invalid_request even when admission is full.
    let mut invalid = save(&before, "invalid-while-overloaded");
    invalid.schema_version += 1;
    let mut socket = UnixStream::connect(&fixture.socket).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .write_all(
            &serde_json::to_vec(&Request::Submit {
                protocol_version: PROTOCOL_VERSION,
                command: Box::new(invalid),
            })
            .unwrap(),
        )
        .unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    let mut response = Vec::new();
    socket.read_to_end(&mut response).unwrap();
    let response: Response = serde_json::from_slice(&response).unwrap();

    drop(release);
    assert!(!pending.is_empty());
    assert_eq!(full.unwrap().code, CommandErrorCode::Unavailable);
    let refused = refused.unwrap_err();
    assert_eq!(refused.code, CommandErrorCode::Unavailable);
    assert!(refused.receipt.is_none());
    assert_eq!(status.unwrap().version, before.version);
    assert_eq!(saved_receipt.unwrap(), Some(receipt));
    assert_eq!(refused_receipt.unwrap(), None);
    assert_eq!(
        response.error.unwrap().code,
        CommandErrorCode::InvalidRequest
    );
    assert!(response.receipt.is_none());
    for receiver in pending {
        // The first command can advance the version; later stale decisions
        // must still receive a definitive reply once the runner resumes.
        let _ = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert!(client.receipt("overloaded").unwrap().is_none());
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();
}

#[test]
fn a_lost_socket_reply_is_recovered_without_starting_a_second_run() {
    let fixture = Fixture::new();
    let channel = fixture.channel();
    let (server, client) = fixture.start(&channel);
    let command = request(
        &client.status().unwrap(),
        "lost-start-reply",
        Intent::Start {
            objective: "Keep the accepted job when its reply is lost".into(),
            origin_task: None,
            definition: None,
        },
    );
    let wire = Request::Submit {
        protocol_version: PROTOCOL_VERSION,
        command: Box::new(command.clone()),
    };
    let mut socket = UnixStream::connect(&fixture.socket).unwrap();
    socket
        .write_all(&serde_json::to_vec(&wire).unwrap())
        .unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    drop(socket); // The server can accept the command, but its reply is lost.

    let receipt = await_receipt(&client, &command.request_id);
    assert_eq!(receipt.status, CommandStatus::Completed);
    let duplicate = client.submit(command).unwrap();
    assert_eq!(duplicate, receipt);
    let view = client.status().unwrap();
    let run = view.run.unwrap();
    assert_eq!(Some(run.id), receipt.run_id);
    assert_eq!(
        run.objective,
        "Keep the accepted job when its reply is lost"
    );
    assert_eq!(
        run.events
            .iter()
            .filter(|event| event.kind == "started")
            .count(),
        1
    );
    assert!(run.nodes.values().all(|node| node.attempt == 0));
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();
}

#[test]
fn a_receipt_survives_a_full_controller_restart_without_reapplying_the_edit() {
    let fixture = Fixture::new();
    let channel = fixture.channel();
    let (server, client) = fixture.start(&channel);
    let before = client.status().unwrap();
    let mut definition = before.definition.clone();
    definition.name = "Durable client edit".into();
    let command = request(
        &before,
        "durable-edit",
        Intent::Save {
            definition,
            expected_version: before.version,
        },
    );
    let receipt = client.submit(command.clone()).unwrap();
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();

    let channel = fixture.channel();
    let (server, client) = fixture.start(&channel);
    let version = client.status().unwrap().version;
    assert_eq!(
        client.receipt(&command.request_id).unwrap(),
        Some(receipt.clone())
    );
    assert_eq!(client.submit(command.clone()).unwrap(), receipt);
    assert_eq!(client.status().unwrap().version, version);
    assert_eq!(
        client.status().unwrap().definition.name,
        "Durable client edit"
    );
    let mut conflicting = command;
    conflicting.intent = Intent::Pause;
    assert_eq!(
        client.submit(conflicting).unwrap_err().code,
        CommandErrorCode::Conflict
    );
    assert_eq!(client.status().unwrap().version, version);
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();
}

#[test]
fn an_old_run_identity_is_refused_even_with_the_current_store_revision() {
    let fixture = Fixture::new();
    let channel = fixture.channel();
    let (server, client) = fixture.start(&channel);
    let start = request(
        &client.status().unwrap(),
        "identity-start",
        Intent::Start {
            objective: "Check a stale run guard".into(),
            origin_task: None,
            definition: None,
        },
    );
    client.submit(start).unwrap();
    let before = client.status().unwrap();
    let mut stale = request(&before, "old-run-cancel", Intent::Cancel);
    stale.expected_run_id = Some("another-run".into());
    assert_eq!(
        client.submit(stale).unwrap_err().code,
        CommandErrorCode::Conflict
    );
    let after = client.status().unwrap();
    assert_eq!(after.run, before.run);
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();
}

#[test]
fn an_existing_non_socket_endpoint_is_preserved() {
    let fixture = Fixture::new();
    let channel = fixture.channel();
    std::fs::write(&fixture.socket, b"existing user file").unwrap();
    assert!(Server::start_at(channel.clone(), fixture.socket.clone()).is_err());
    assert_eq!(
        std::fs::read(&fixture.socket).unwrap(),
        b"existing user file"
    );
    channel.finish_autonomous().unwrap();
}

#[test]
fn an_observer_cannot_publish_a_second_controller_endpoint() {
    let fixture = Fixture::new();
    let owner = fixture.channel();
    assert!(owner.snapshot().unwrap().can_control);
    let observer = fixture.channel();
    assert!(!observer.snapshot().unwrap().can_control);
    assert!(Server::start_at(observer.clone(), fixture.socket.clone()).is_err());
    assert!(!fixture.socket.exists());
    assert!(owner.snapshot().unwrap().can_control);
    observer.finish_autonomous().unwrap();
    owner.finish_autonomous().unwrap();
}

#[test]
fn malformed_and_wrong_version_requests_leave_the_controller_available() {
    let fixture = Fixture::new();
    let channel = fixture.channel();
    let (server, client) = fixture.start(&channel);
    let before = client.status().unwrap();
    for bytes in [
        b"{malformed".to_vec(),
        serde_json::to_vec(&Request::Status {
            protocol_version: PROTOCOL_VERSION + 1,
        })
        .unwrap(),
    ] {
        let mut socket = UnixStream::connect(&fixture.socket).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.write_all(&bytes).unwrap();
        socket.shutdown(Shutdown::Write).unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).unwrap();
        let response: serde_json::Value = serde_json::from_slice(&response).unwrap();
        assert!(response.get("error").is_some_and(|error| !error.is_null()));
        let after = client.status().unwrap();
        assert!(after.can_control);
        assert_eq!(after.definition, before.definition);
        assert_eq!(after.run, before.run);
    }
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();
}

#[test]
fn start_replay_after_lost_reply_starts_one_run() {
    use workflow::start::{ObjectiveSource, StartInputs, start};

    let fixture = Fixture::new();
    let channel = fixture.channel();
    let (server, client) = fixture.start(&channel);
    let saved = client.status().unwrap().definition;
    let mut definition = saved.clone();
    definition.name = "Factory unit".into();
    definition.nodes.retain(|node| node.id != "pr");
    definition.edges.retain(|edge| edge.to != "pr");
    assert!(definition.validate().is_empty());
    let base = fixture.root.parent().unwrap().to_owned();
    std::fs::write(
        base.join("objective.md"),
        "Start once across a lost reply\n",
    )
    .unwrap();
    std::fs::write(
        base.join("definition.json"),
        serde_json::to_vec(&definition).unwrap(),
    )
    .unwrap();
    let inputs = StartInputs {
        objective: ObjectiveSource::File(base.join("objective.md")),
        definition: Some(base.join("definition.json")),
        max_effort: None,
    };
    let request_file = base.join("unit.start.1.json");

    let lost = start(
        &fixture.repository,
        &request_file,
        &inputs,
        || client.status(),
        |command| {
            let wire = Request::Submit {
                protocol_version: PROTOCOL_VERSION,
                command: Box::new(command),
            };
            let mut socket = UnixStream::connect(&fixture.socket).unwrap();
            socket
                .write_all(&serde_json::to_vec(&wire).unwrap())
                .unwrap();
            socket.shutdown(Shutdown::Write).unwrap();
            drop(socket);
            Err(workflow::command::CommandError::new(
                CommandErrorCode::OutcomeUnknown,
                "reply lost",
            ))
        },
    )
    .unwrap_err();
    assert_eq!(lost.code, CommandErrorCode::OutcomeUnknown);
    let saved_request: CommandRequest =
        serde_json::from_slice(&std::fs::read(&request_file).unwrap()).unwrap();
    let accepted = await_receipt(&client, &saved_request.request_id);
    assert_eq!(accepted.status, CommandStatus::Completed);

    let replayed = start(
        &fixture.repository,
        &request_file,
        &inputs,
        || panic!("a replay must not read status"),
        |command| client.submit(command),
    )
    .unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.receipt, accepted);

    let view = client.status().unwrap();
    let run = view.run.unwrap();
    assert_eq!(Some(&run.id), accepted.run_id.as_ref());
    assert_eq!(run.objective, "Start once across a lost reply\n");
    assert!(run.definition.node("pr").is_none());
    assert_eq!(view.definition, saved);
    assert_eq!(
        run.events
            .iter()
            .filter(|event| event.kind == "started")
            .count(),
        1
    );
    server.stop().unwrap();
    channel.finish_autonomous().unwrap();
    let stored = Store::open(fixture.root.clone())
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.command_receipts.keys().collect::<Vec<_>>(),
        [&saved_request.request_id]
    );
    let runs = std::fs::read_dir(fixture.root.join("runs"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().join("run.json").exists())
        .count();
    assert_eq!(runs, 1);
}
