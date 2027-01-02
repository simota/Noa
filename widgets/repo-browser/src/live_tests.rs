//! Local review and reconnect acceptance tests against real Git and IPC.

use super::*;
use crate::git::tests::{TempRepo, add_worktree, commit_file, git as fixture_git, temp_repo};

fn root(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn local_build(path: &Path, mode: DiffMode, comparison: &ComparisonSelection) -> LastBuild {
    build_local_snapshot(
        path.to_str(),
        &[],
        mode,
        None,
        &mut git::MergePredictions::default(),
        &mut git::CommitCache::default(),
        comparison,
    )
}

#[test]
fn local_review_supports_unstaged_staged_and_branch_changes() {
    let repo = temp_repo("local-modes", "main");
    fixture_git(&repo.0, &["checkout", "-qb", "feature"]);
    commit_file(&repo.0, "committed.rs", "committed content\n");
    std::fs::write(repo.0.join("staged.rs"), "staged content\n").unwrap();
    fixture_git(&repo.0, &["add", "staged.rs"]);
    std::fs::write(repo.0.join("untracked.rs"), "untracked content\n").unwrap();
    let selection = ComparisonSelection::default();
    for (mode, path, content) in [
        (DiffMode::Unstaged, "untracked.rs", "untracked content"),
        (DiffMode::Staged, "staged.rs", "staged content"),
        (DiffMode::VsMain, "committed.rs", "committed content"),
    ] {
        let build = local_build(&repo.0, mode, &selection);
        assert_eq!(build.data.repos.len(), 1);
        assert_eq!(build.data.repos[0].worktrees.len(), 1);
        let wt = &build.data.repos[0].worktrees[0];
        assert!(wt.panes.is_empty());
        assert_eq!(
            wt.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec![path]
        );
        assert!(build.file_diff(&wt.cwd, path).contains(content));
        let snapshot = build.local_snapshot("test outage", repo.0.to_str(), None, None);
        assert!(matches!(snapshot.link, Link::Local(_)));
        assert!(!snapshot.can_focus && !snapshot.can_send);
        assert_eq!(
            snapshot.comparisons[&build.data.repos[0].root]
                .resolved
                .as_ref()
                .unwrap()
                .name,
            "main"
        );
    }
}

#[test]
fn local_comparison_keeps_listing_patch_history_and_prediction_on_one_base() {
    let repo = temp_repo("local-comparison", "main");
    let _cleanup = TempRepo(format!("{}-wt", repo.0.display()).into());
    fixture_git(&repo.0, &["branch", "develop"]);
    let feature = add_worktree(&repo, "feature", "feature");
    commit_file(&feature, "old.rs", "feature change\n");
    commit_file(&repo.0, "old.rs", "main change\n");
    let selection = ComparisonSelection {
        default: Some("develop".into()),
        ..Default::default()
    };
    let build = local_build(&feature, DiffMode::VsMain, &selection);
    let wt = build.data.repos[0]
        .worktrees
        .iter()
        .find(|w| w.cwd == root(&feature))
        .unwrap();
    assert_eq!(wt.files.len(), 1);
    assert_eq!(wt.files[0].path, "old.rs");
    assert_eq!(wt.commits.len(), 1);
    assert!(
        wt.merge_conflicts.is_empty(),
        "develop is an ancestor, unlike main"
    );
    let original = build.file_diff(&wt.cwd, "old.rs");
    assert!(original.contains("+feature change"));
    assert!(!original.contains("main change"));
    // A ref moving between the listing and file selection must not change
    // the patch's base until the next complete refresh.
    fixture_git(&repo.0, &["branch", "-f", "develop", "feature"]);
    assert_eq!(build.file_diff(&wt.cwd, "old.rs"), original);
    let refreshed = local_build(&feature, DiffMode::VsMain, &selection);
    let wt = refreshed.data.repos[0]
        .worktrees
        .iter()
        .find(|w| w.cwd == root(&feature))
        .unwrap();
    assert!(wt.files.is_empty() && wt.commits.is_empty() && wt.merge_conflicts.is_empty());
}

#[test]
fn local_merge_reload_uses_the_selected_base_after_prediction_is_lost() {
    let repo = temp_repo("local-merge-base", "main");
    let _cleanup = TempRepo(format!("{}-wt", repo.0.display()).into());
    let develop = add_worktree(&repo, "develop", "develop");
    let feature = add_worktree(&repo, "feature", "feature");
    commit_file(&develop, "old.rs", "develop change\n");
    commit_file(&feature, "old.rs", "feature change\n");
    let selection = ComparisonSelection {
        default: Some("develop".into()),
        ..Default::default()
    };
    let build = local_build(&feature, DiffMode::VsMain, &selection);
    let cwd = root(&feature);
    let wanted = (cwd, "old.rs".into(), 4);
    let answer = merge_entry(
        &mut None,
        Some(&wanted),
        &mut git::MergePredictions::default(),
        &build.data,
        &build.comparisons,
    )
    .unwrap();
    assert!(
        answer.2.contains("<<<<<<<")
            && answer.2.contains("develop change")
            && answer.2.contains("feature change")
    );
    assert_eq!(answer.3, 4);
}

#[test]
fn invalid_base_is_acknowledged_and_auto_recovers_without_fallback() {
    let repo = temp_repo("local-invalid-base", "main");
    fixture_git(&repo.0, &["checkout", "-qb", "feature"]);
    commit_file(&repo.0, "feature.rs", "feature\n");
    let mut selection = ComparisonSelection::default();
    assert!(selection.set(root(&repo.0), Some("does-not-exist".into()), 2));
    assert!(!selection.set(root(&repo.0), Some("main".into()), 1));
    let failed = local_build(&repo.0, DiffMode::VsMain, &selection);
    assert_eq!(failed.base_request, 2);
    assert!(failed.comparisons[&root(&repo.0)].resolved.is_none());
    assert!(failed.comparisons[&root(&repo.0)].error.is_some());
    assert!(failed.data.repos[0].worktrees[0].files.is_empty());
    assert!(failed.data.repos[0].worktrees[0].note.is_some());
    assert!(selection.set(root(&repo.0), None, 3));
    let recovered = local_build(&repo.0, DiffMode::VsMain, &selection);
    assert_eq!(recovered.base_request, 3);
    assert_eq!(recovered.data.repos[0].worktrees[0].files.len(), 1);
}

#[test]
fn missing_local_path_is_not_reported_as_an_empty_healthy_repository() {
    let repo = temp_repo("local-missing", "main");
    let missing = repo.0.join("missing");
    let build = local_build(
        &missing,
        DiffMode::Unstaged,
        &ComparisonSelection::default(),
    );
    let snapshot = build.local_snapshot("server unavailable", missing.to_str(), None, None);
    assert!(snapshot.data.repos.is_empty());
    assert!(
        matches!(snapshot.link, Link::Down(ref why) if why.contains("Git worktree を読めません"))
    );
    assert!(!snapshot.can_focus && !snapshot.can_send);
}

#[test]
fn remembered_repositories_remain_readable_without_an_explicit_worktree() {
    let repo = temp_repo("local-remembered", "main");
    let initial = local_build(&repo.0, DiffMode::Unstaged, &ComparisonSelection::default());
    let build = build_local_snapshot(
        None,
        &repository_anchors(&initial.data),
        DiffMode::Unstaged,
        None,
        &mut git::MergePredictions::default(),
        &mut git::CommitCache::default(),
        &ComparisonSelection::default(),
    );
    assert_eq!(build.data, initial.data);
    assert!(matches!(
        build.local_snapshot("offline", None, None, None).link,
        Link::Local(_)
    ));
}

#[test]
fn a_removed_worker_anchor_does_not_hide_the_surviving_repository() {
    let repo = temp_repo("local-removed-anchor", "main");
    let _cleanup = TempRepo(format!("{}-wt", repo.0.display()).into());
    let worker = add_worktree(&repo, "worker", "aaa-worker");
    let asked = root(&worker);
    let selection = ComparisonSelection::default();
    let initial = local_build(&worker, DiffMode::Unstaged, &selection);
    assert_eq!(initial.data.repos[0].worktrees[0].cwd, asked);
    let anchors = repository_anchors(&initial.data);
    fixture_git(&repo.0, &["worktree", "remove", &asked]);

    // The explicit startup path can be the deleted worker as well. The
    // repository's main checkout still supplies the current local view.
    let restored = build_local_snapshot(
        Some(&asked),
        &anchors,
        DiffMode::Unstaged,
        None,
        &mut git::MergePredictions::default(),
        &mut git::CommitCache::default(),
        &selection,
    );
    assert_eq!(restored.data.repos.len(), 1);
    assert_eq!(restored.data.repos[0].root, root(&repo.0));
    assert_eq!(restored.data.repos[0].worktrees.len(), 1);
    assert_eq!(restored.data.repos[0].worktrees[0].cwd, root(&repo.0));
    assert!(matches!(
        restored
            .local_snapshot("offline", Some(&asked), None, None)
            .link,
        Link::Local(_)
    ));
}

#[test]
fn a_bare_repository_uses_its_known_worktree_as_a_fallback_anchor() {
    let repo = temp_repo("local-bare-anchor", "main");
    let bare = TempRepo(format!("{}-bare.git", repo.0.display()).into());
    let checkout = TempRepo(format!("{}-checkout", repo.0.display()).into());
    fixture_git(
        &repo.0,
        &[
            "clone",
            "--bare",
            "--quiet",
            repo.0.to_str().unwrap(),
            bare.0.to_str().unwrap(),
        ],
    );
    fixture_git(
        &bare.0,
        &[
            "worktree",
            "add",
            "--quiet",
            checkout.0.to_str().unwrap(),
            "main",
        ],
    );
    let selection = ComparisonSelection::default();
    let initial = local_build(&checkout.0, DiffMode::Unstaged, &selection);
    let anchors = repository_anchors(&initial.data);
    assert_eq!(anchors[0].root, root(&bare.0));
    let restored = build_local_snapshot(
        None,
        &anchors,
        DiffMode::Unstaged,
        None,
        &mut git::MergePredictions::default(),
        &mut git::CommitCache::default(),
        &selection,
    );
    assert_eq!(restored.data, initial.data);
    assert_eq!(restored.data.repos[0].worktrees[0].cwd, root(&checkout.0));
}

#[test]
fn an_expired_retry_interval_processes_one_queued_action_before_reconnecting() {
    let (sender, receiver) = mpsc::channel();
    sender
        .send(Command::SetBase {
            repo_root: "/repo".into(),
            reference: Some("refs/heads/develop".into()),
            request: 1,
        })
        .unwrap();
    sender.send(Command::Refresh).unwrap();
    // Model a Git scan that finished after the retry interval, without
    // sleeping or depending on repository size or machine speed.
    let elapsed = Instant::now() - Duration::from_secs(1);
    let (command, retry_due) = local_command_before_retry(&receiver, elapsed);
    let Ok(Command::SetBase {
        repo_root,
        reference,
        request,
    }) = command
    else {
        panic!("a slow scan must not starve the queued comparison change");
    };
    let mut selection = ComparisonSelection::default();
    assert!(selection.set(repo_root, reference, request));
    assert_eq!(
        selection.by_repo["/repo"].as_deref(),
        Some("refs/heads/develop")
    );
    assert!(retry_due, "pending commands must not postpone a due retry");
    assert!(
        matches!(receiver.try_recv(), Ok(Command::Refresh)),
        "only one action is taken before retrying"
    );
    let (empty, retry_due) = local_command_before_retry(&receiver, elapsed);
    assert!(matches!(empty, Err(TryRecvError::Empty)) && retry_due);

    sender.send(Command::Refresh).unwrap();
    let (command, retry_due) =
        local_command_before_retry(&receiver, Instant::now() + Duration::from_secs(60));
    assert!(matches!(command, Ok(Command::Refresh)) && !retry_due);
}

fn wait_for(channel: &Channel, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = channel
            .snapshots
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("snapshot before deadline");
        if wanted(&snapshot) {
            return snapshot;
        }
    }
}

#[test]
fn disconnected_feed_loads_content_refreshes_and_rejects_pane_actions() {
    let repo = temp_repo("local-feed", "main");
    fixture_git(&repo.0, &["checkout", "-qb", "feature"]);
    commit_file(&repo.0, "feature.rs", "committed feature\n");
    std::fs::write(repo.0.join("draft.rs"), "first draft\n").unwrap();
    let asked = root(&repo.0);
    let (channel, feed) = test_channel();
    let thread = std::thread::spawn(move || {
        run_with_connector(
            feed.snapshots,
            Outbox {
                notices: feed.notices,
                delivered: feed.delivered,
                launched: feed.launched,
            },
            feed.commands,
            Some(asked),
            None,
            Arc::new(|| {}),
            || Err("test disconnected".into()),
        )
    });
    let first = wait_for(&channel, |s| matches!(s.link, Link::Local(_)));
    let cwd = first.data.repos[0].worktrees[0].cwd.clone();
    channel.send(Command::LoadDiff {
        cwd: cwd.clone(),
        path: "draft.rs".into(),
    });
    let diff = wait_for(&channel, |s| {
        s.selected_diff
            .as_ref()
            .is_some_and(|d| d.2.contains("first draft"))
    });
    assert!(!diff.can_focus && !diff.can_send);
    std::fs::write(repo.0.join("draft.rs"), "updated draft\n").unwrap();
    channel.send(Command::Refresh);
    wait_for(&channel, |s| {
        s.selected_diff
            .as_ref()
            .is_some_and(|d| d.2.contains("updated draft"))
    });
    let sha = first.data.repos[0].worktrees[0].commits[0].sha.clone();
    channel.send(Command::LoadCommit { cwd, sha });
    wait_for(&channel, |s| {
        s.selected_commit
            .as_ref()
            .is_some_and(|d| d.2.contains("committed feature"))
    });
    channel.send(Command::SendText {
        pane_id: 99,
        text: "never send".into(),
        submit: true,
    });
    assert!(
        channel
            .notices
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .contains("Noa 未接続")
    );
    assert!(channel.delivered.try_recv().is_err() && channel.launched.try_recv().is_err());
    drop(channel);
    thread.join().unwrap();
}

#[test]
fn initially_local_feed_remembers_siblings_and_recovers_an_unreadable_repository() {
    let repo = temp_repo("local-feed-remembers", "main");
    let _cleanup = TempRepo(format!("{}-wt", repo.0.display()).into());
    let worker = add_worktree(&repo, "worker", "aaa-worker");
    let worker_root = root(&worker);
    let main_root = root(&repo.0);
    let asked = worker_root.clone();
    let (channel, feed) = test_channel();
    let thread = std::thread::spawn(move || {
        run_with_connector(
            feed.snapshots,
            Outbox {
                notices: feed.notices,
                delivered: feed.delivered,
                launched: feed.launched,
            },
            feed.commands,
            Some(asked),
            None,
            Arc::new(|| {}),
            || Err("always offline".into()),
        )
    });
    let first = wait_for(&channel, |s| matches!(s.link, Link::Local(_)));
    assert_eq!(first.data.repos[0].worktrees.len(), 2);
    assert_eq!(first.data.repos[0].worktrees[0].cwd, worker_root);
    fixture_git(&repo.0, &["worktree", "remove", &worker_root]);
    std::fs::write(repo.0.join("survivor.rs"), "still reviewable\n").unwrap();
    channel.send(Command::Refresh);
    let remaining = wait_for(&channel, |s| {
        matches!(s.link, Link::Local(_))
            && s.data.repos.len() == 1
            && s.data.repos[0].worktrees.len() == 1
            && s.selected_diff
                .as_ref()
                .is_some_and(|d| d.2.contains("still reviewable"))
    });
    assert_eq!(remaining.data.repos[0].worktrees[0].cwd, main_root);

    // An empty local scan cannot prove that a known repository is gone
    // permanently. Preserve its anchor until its directory returns.
    let away = TempRepo(format!("{}-temporarily-away", repo.0.display()).into());
    std::fs::rename(&repo.0, &away.0).unwrap();
    channel.send(Command::Refresh);
    wait_for(&channel, |s| {
        matches!(s.link, Link::Down(_)) && s.data.repos.is_empty()
    });
    std::fs::rename(&away.0, &repo.0).unwrap();
    channel.send(Command::Refresh);
    let recovered = wait_for(&channel, |s| matches!(s.link, Link::Local(_)));
    assert_eq!(recovered.data.repos.len(), 1);
    assert_eq!(recovered.data.repos[0].worktrees[0].cwd, main_root);
    assert!(!recovered.can_focus && !recovered.can_send);
    drop(channel);
    thread.join().unwrap();
}

struct ReadOnlyPanels(Arc<Vec<Panel>>);

impl noa_ipc::IpcBackend for ReadOnlyPanels {
    fn list_panels(&self) -> Arc<Vec<Panel>> {
        self.0.clone()
    }
    fn get_text(
        &self,
        _: u64,
        _: TextSource,
        _: usize,
    ) -> Result<noa_ipc::TextResult, noa_ipc::IpcError> {
        Ok(noa_ipc::TextResult {
            text: "connected pane".into(),
            truncated: false,
            alternate_screen: false,
        })
    }
    fn get_grid(&self, _: u64, _: u64, _: u64) -> Result<noa_ipc::GridResult, noa_ipc::IpcError> {
        Err(noa_ipc::IpcError::Unsupported("test grid"))
    }
    fn send_text(
        &self,
        _: u64,
        _: &str,
        _: bool,
        _: bool,
        _: bool,
    ) -> Result<(), noa_ipc::IpcError> {
        panic!("read-only connection must never reach the input backend")
    }
    fn focus_pane(&self, _: u64) -> Result<(), noa_ipc::IpcError> {
        panic!("read-only connection must never reach the control backend")
    }
    fn new_tab(&self, _: Option<u64>) -> Result<u64, noa_ipc::IpcError> {
        panic!("read-only connection must never create a tab")
    }
    fn split(&self, _: u64, _: noa_ipc::SplitDirection) -> Result<u64, noa_ipc::IpcError> {
        panic!("read-only connection must never create a split")
    }
    fn close_pane(&self, _: u64) -> Result<(), noa_ipc::IpcError> {
        panic!("read-only connection must never close a pane")
    }
}

#[test]
fn reconnect_restores_panes_without_duplicates_or_expanding_scopes() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let repo = temp_repo("local-reconnect", "main");
    let asked = root(&repo.0);
    let panel: Panel = serde_json::from_value(serde_json::json!({
        "paneId": "1", "windowId": "1", "windowGroupId": "1", "name": "test",
        "cwd": asked, "cols": 80, "rows": 24, "focused": true, "process": "codex",
        "busy": false, "attention": false, "preview": []
    }))
    .unwrap();
    let scopes = ScopeSet::from_strings(["read"]);
    let server = noa_ipc::Server::start(
        noa_ipc::ServerConfig {
            port: 0,
            bind_addr: noa_ipc::ServerConfig::DEFAULT_BIND_ADDR,
            token: "repo-browser-test-token".into(),
            allowed_scopes: scopes,
            hello_deadline: noa_ipc::ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: noa_ipc::ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: noa_ipc::ServerConfig::DEFAULT_MAX_CONNECTIONS,
        },
        Arc::new(ReadOnlyPanels(Arc::new(vec![panel]))),
        noa_ipc::Broadcaster::new(),
    )
    .unwrap();
    let url = format!("ws://127.0.0.1:{}/", server.port());
    let available = Arc::new(AtomicBool::new(false));
    let ready = available.clone();
    let (channel, feed) = test_channel();
    let thread = std::thread::spawn(move || {
        run_with_connector(
            feed.snapshots,
            Outbox {
                notices: feed.notices,
                delivered: feed.delivered,
                launched: feed.launched,
            },
            feed.commands,
            Some(asked),
            None,
            Arc::new(|| {}),
            move || {
                if !ready.load(Ordering::Acquire) {
                    return Err("test outage".into());
                }
                Client::connect(&url, "repo-browser-test-token", scopes).map_err(|e| e.to_string())
            },
        )
    });
    let local = wait_for(&channel, |s| matches!(s.link, Link::Local(_)));
    let expected_root = local.data.repos[0].root.clone();
    assert!(local.data.repos[0].worktrees[0].panes.is_empty());
    available.store(true, Ordering::Release);
    let live = wait_for(&channel, |s| s.link == Link::Live);
    assert_eq!(live.data.repos.len(), 1);
    assert_eq!(live.data.repos[0].root, expected_root);
    assert_eq!(live.data.repos[0].worktrees.len(), 1);
    assert_eq!(live.data.repos[0].worktrees[0].panes.len(), 1);
    assert_eq!(
        live.data.repos[0].worktrees[0].panes[0].terminal_tail,
        "connected pane"
    );
    assert!(!live.can_focus && !live.can_send);
    channel.send(Command::Focus(1));
    assert!(
        channel
            .notices
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .contains("フォーカス失敗")
    );
    drop(channel);
    drop(server);
    thread.join().unwrap();
}
