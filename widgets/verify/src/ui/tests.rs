use super::*;

use std::cell::RefCell;
use std::rc::Rc;

use noa_gpui_core::widgets::{
    Button, Image, PopUpButton, ScrollView, SegmentedControl, Switch, TextArea, TextField,
    TextView, Toast,
};
use verify::model::reduce::Event;
use verify::model::types::{
    AgentChoice, BuiltinStrategy, CriteriaEdit, MIN_PANEL, Priority, Strategy, StrategyChoice,
    TargetKind, VerifierChoice,
};
use verify::store::Store;

use verify::auto_assign::{self, Assignment, AutoRecord, Job, PlanError, Planning};

use crate::installed::Installed;
use crate::live::{FakeLink, OpenPanes};

thread_local! {
    /// Run once right after a stored view read its log, before it goes on
    /// (a test's stand-in for another window writing at that moment).
    static AFTER_STORED_READ: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

/// Called by `show_stored` after its read (tests only).
pub(super) fn after_stored_read() {
    if let Some(hook) = AFTER_STORED_READ.with(|h| h.borrow_mut().take()) {
        hook();
    }
}

fn acts(screen: &Verify) -> Vec<Action> {
    screen.actions.iter().map(|(_, a)| a.clone()).collect()
}

fn widget_for(screen: &Verify, action: &Action) -> Option<WidgetId> {
    screen
        .actions
        .iter()
        .find(|(_, a)| a == action)
        .map(|(id, _)| *id)
}

fn act(screen: &mut Verify, action: Action) {
    let mut text = TextStore::new(Default::default());
    screen.handle_action(action, &mut text);
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("noa-verify-ui-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `log` written as the stored log `root/<name>`.
fn stored_log(root: &Path, name: &str, log: &[Vec<Event>]) -> PathBuf {
    let dir = root.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    let mut store = Store::create(&dir, &log[0]).unwrap();
    store.append_all(&log[1..]).unwrap();
    dir
}

/// The finished demo verification written as a stored log under `root`.
fn stored_demo(root: &Path) -> PathBuf {
    stored_log(root, crate::demo::DONE_ID, &crate::demo::log())
}

/// The held demo (interrupted after round 1) stored under `root`.
fn stored_unfinished(root: &Path) -> PathBuf {
    stored_log(root, crate::demo::HELD_ID, &crate::demo::held_log())
}

/// A report that every kind is installed, already delivered.
fn installed_all() -> Receiver<Installed> {
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(Installed::Found(AgentKind::ALL.to_vec())).unwrap();
    rx
}

/// A live screen whose check already reported every kind installed.
fn live_ready(channel: Channel) -> Verify {
    let mut screen = Verify::live(channel, installed_all());
    screen.poll_live(&mut TextStore::new(Default::default()));
    screen
}

/// The same, showing the verification stored in `dir`.
fn stored_ready(channel: Channel, dir: &Path) -> Verify {
    let mut screen = Verify::live_stored(channel, installed_all(), dir);
    screen.poll_live(&mut TextStore::new(Default::default()));
    screen
}

fn snapshot(session: Session, dirs: Option<(PathBuf, PathBuf)>, generation: u64) -> Snapshot {
    let (reply_root, session_dir) = match dirs {
        Some((reply, dir)) => (Some(reply), Some(dir)),
        None => (None, None),
    };
    Snapshot {
        link: Link::Live,
        session: Some(Arc::new(session)),
        reply_root,
        session_dir,
        generation,
    }
}

/// Feeds `session` to a live screen as its runner would.
fn live_with(session: Session) -> (Verify, FakeLink) {
    let (channel, link) = Channel::fake();
    let mut screen = live_ready(channel);
    link.snapshots.send(snapshot(session, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    (screen, link)
}

/// The same, with the store and reply dirs a runner's snapshot carries.
fn live_with_dirs(session: Session, reply: &Path) -> (Verify, FakeLink) {
    let (channel, link) = Channel::fake();
    let mut screen = live_ready(channel);
    link.snapshots
        .send(snapshot(
            session,
            Some((
                reply.to_owned(),
                PathBuf::from("/data/noa/verifications/ver-demo"),
            )),
            0,
        ))
        .unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    (screen, link)
}

const REPLY: &str = "/w/.noa/verify/ver-demo";

fn commands(link: &FakeLink) -> Vec<Command> {
    link.commands.try_iter().map(|(_, c)| c).collect()
}

/// Every label's and tag's text in `root`'s subtree, in tree order.
fn labels_under(tree: &UiTree, root: WidgetId) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.is_hidden(id) {
            continue;
        }
        if let Some(label) = tree.get::<Label>(id) {
            out.push(label.text().to_owned());
        } else if let Some(tag) = tree.get::<Tag>(id) {
            out.push(tag.text().to_owned());
        } else if let Some(button) = tree.get::<Button>(id) {
            out.push(button.label().to_owned());
        } else if let Some(switch) = tree.get::<SegmentedControl>(id) {
            use noa_gpui_core::Widget as _;
            out.extend(
                switch
                    .accessibility_items()
                    .iter()
                    .filter_map(|segment| segment.label().map(str::to_owned)),
            );
        }
        stack.extend(tree.children(id).iter().rev());
    }
    out
}

/// Every label of the right pane, joined.
fn all_text(screen: &Verify) -> String {
    labels_under(&screen.tree, screen.right_host).join("\n")
}

fn toasts(screen: &Verify) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack: Vec<WidgetId> = screen.tree.overlays().collect();
    while let Some(id) = stack.pop() {
        if let Some(toast) = screen.tree.get::<Toast>(id) {
            out.push(toast.message().to_owned());
        }
        stack.extend(screen.tree.children(id).iter().rev());
    }
    out
}

fn press(screen: &mut Verify, key: noa_gpui_core::Key) {
    let mut text = TextStore::new(Default::default());
    Screen::dispatch(
        screen,
        UiEvent::KeyDown {
            key,
            modifiers: Default::default(),
        },
        &mut text,
    );
}

/// Presses the visible button carrying `action` from the keyboard (focus,
/// then Space), as a person would.
fn press_button(screen: &mut Verify, action: &Action) {
    press_button_with_text(screen, action, &mut TextStore::new(Default::default()));
}

/// Once laid out, widgets keep text-layout ids from that window's store.
/// Later input and layout passes must keep using the same store.
fn press_button_with_text(screen: &mut Verify, action: &Action, text: &mut TextStore) {
    let id = widget_for(screen, action).unwrap_or_else(|| panic!("no button for {action:?}"));
    assert!(!screen.tree.is_hidden(id), "{action:?} is hidden");
    screen.tree.set_focus(Some(id));
    assert_eq!(
        screen.tree.focused(),
        Some(id),
        "{action:?} cannot take focus"
    );
    Screen::dispatch(
        screen,
        UiEvent::KeyDown {
            key: noa_gpui_core::Key::Space,
            modifiers: Default::default(),
        },
        text,
    );
}

fn choose_with_text(screen: &mut Verify, action: &Action, text: &mut TextStore) {
    let id = widget_for(screen, action).unwrap_or_else(|| panic!("no switch for {action:?}"));
    assert!(!screen.tree.is_hidden(id), "{action:?} is hidden");
    let to = screen
        .actions
        .iter()
        .filter(|(w, _)| *w == id)
        .position(|(_, a)| a == action)
        .unwrap();
    let from = segment_shown(screen, id);
    screen.tree.set_focus(Some(id));
    let key = if to > from {
        noa_gpui_core::Key::ArrowRight
    } else {
        noa_gpui_core::Key::ArrowLeft
    };
    for key in std::iter::repeat_n(key, to.abs_diff(from)).chain([noa_gpui_core::Key::Space]) {
        Screen::dispatch(
            screen,
            UiEvent::KeyDown {
                key,
                modifiers: Default::default(),
            },
            text,
        );
    }
}

fn choose(screen: &mut Verify, action: &Action) {
    choose_with_text(screen, action, &mut TextStore::new(Default::default()));
}

fn segment_shown(screen: &Verify, id: WidgetId) -> usize {
    screen
        .tree
        .get::<SegmentedControl>(id)
        .expect("a segmented switch")
        .selected()
        .iter()
        .position(|on| *on)
        .unwrap()
}

fn segment_on(screen: &Verify, action: &Action) -> bool {
    let id = widget_for(screen, action).unwrap();
    let at = screen
        .actions
        .iter()
        .filter(|(w, _)| *w == id)
        .position(|(_, a)| a == action)
        .unwrap();
    segment_shown(screen, id) == at
}

/// The smallest window the app allows, in logical pixels.
const SMALLEST: (f32, f32) = (MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);

/// Lays `screen` out in a window of `size`, as `--snapshot` does.
fn lay_out(screen: &mut Verify, size: (f32, f32)) {
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(screen, size, &mut text);
}

fn lay_out_with_text(screen: &mut Verify, size: (f32, f32), text: &mut TextStore) {
    let viewport = noa_gpui_scene::Size::new(size.0, size.1);
    Screen::prepare(screen, viewport, text);
}

/// What under `host` reaches past its right edge: cut off where the pane
/// ends.
fn cut_off(screen: &Verify, host: WidgetId) -> Vec<WidgetId> {
    let edge = screen.tree.window_rect(host).unwrap().right();
    let mut out = Vec::new();
    let mut stack = screen.tree.children(host).to_vec();
    while let Some(id) = stack.pop() {
        if screen
            .tree
            .window_rect(id)
            .is_some_and(|r| r.right() > edge + 0.5)
        {
            out.push(id);
        }
        stack.extend_from_slice(screen.tree.children(id));
    }
    out
}

/// A recorder in place of `open`: what the screen asked to open.
fn record_opens(screen: &mut Verify) -> Rc<RefCell<Vec<Open>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let into = Rc::clone(&seen);
    screen.opener = Box::new(move |open| {
        into.borrow_mut().push(open.clone());
        Ok(())
    });
    seen
}

/// The finished demo as if it had been verified in `workdir`, with its
/// stored copies written there (each holding its own path), so 開く has
/// real files to open. Returns the session and its reply dir.
fn demo_with_files(workdir: &Path) -> (Session, PathBuf) {
    let mut session = crate::demo::session();
    session.workdir = workdir.to_owned();
    session.main_worktree = workdir.to_owned();
    let reply = store::reply_dir(&session);
    let write = |stored: &mut Stored, body: String| {
        let at = reply.join(&stored.path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, &body).unwrap();
        // The record a real ingest makes of what it stored.
        stored.bytes = body.len() as u64;
        stored.digest = verify::capture::digest_bytes(body.as_bytes());
    };
    for item in &mut session.evidence {
        let key = item.key.clone();
        if let Some(stored) = &mut item.stored {
            write(stored, format!("stored copy of {key}\nexit 101\n"));
        }
        let log = match &mut item.rerun {
            Some(
                Rerun::Matched { log, .. }
                | Rerun::Differed { log, .. }
                | Rerun::TimedOut { log }
                | Rerun::NotRun { log, .. },
            ) => log.as_mut(),
            None => None,
        };
        if let Some(stored) = log {
            write(stored, format!("re-run of {key}\n"));
        }
    }
    (session, reply)
}

/// Every file under `dir` with its bytes and modification time.
fn files_with_times(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(at) = stack.pop() {
        for entry in std::fs::read_dir(&at).unwrap().filter_map(Result::ok) {
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                let bytes = std::fs::read(entry.path()).unwrap();
                out.push((entry.path(), bytes, meta.modified().unwrap()));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn key(text: &str) -> EvidenceKey {
    EvidenceKey::new(text)
}

// ---- the start view ----

#[test]
fn the_start_view_offers_the_target_criteria_panel_isolation_and_past_verifications() {
    let screen = Verify::demo_start();
    assert!(!screen.tree.is_hidden(screen.start.root));
    assert!(screen.tree.is_hidden(screen.board));
    let a = acts(&screen);
    for action in [Action::Start, Action::AddPanelRow, Action::PickSpec] {
        assert!(a.contains(&action), "{action:?}");
    }
    assert!(a.iter().any(|a| matches!(a, Action::ResumePast(_))));
    assert!(a.iter().any(|a| matches!(a, Action::OpenPast(_))));
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.kind, TargetKind::Diff);
    assert_eq!(form.panel.len(), 3);
    assert_eq!(
        form.panel[1].strategy,
        StrategyChoice::Builtin(BuiltinStrategy::Falsify)
    );
    assert_eq!(form.judge.setup.model.as_deref(), Some("opus"));
    assert_eq!(form.spec, "docs/specs/cwd-inherit.md");
    assert!(form.confirm, "基準を確認してから検証 is on by default");
    assert_eq!(form.max_rounds, 2);
    assert_eq!(form.isolation, verify::model::types::Isolation::Worktree);
    // The past list: verdict tag and the criteria tally.
    let text = labels_under(&screen.tree, screen.start.root).join("\n");
    assert!(text.contains("過去の検証"), "{text}");
    assert!(
        text.contains("検証済 2 · 不合格 1 · 判定不能 1 · 対象外 1"),
        "{text}"
    );
    assert!(text.contains("不合格"), "{text}");
}

/// Every widget under `root` that Return would press.
fn return_bound(tree: &UiTree, root: WidgetId) -> Vec<WidgetId> {
    use noa_gpui_core::Widget as _;
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree
            .get::<Button>(id)
            .is_some_and(|b| b.key_equivalent().is_some())
        {
            out.push(id);
        }
        stack.extend_from_slice(tree.children(id));
    }
    out
}

#[test]
fn only_the_start_button_takes_return_in_the_start_view() {
    let mut screen = Verify::demo_start();
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(
        return_bound(&screen.tree, screen.start.root),
        vec![screen.start.start_button]
    );
    // Not startable: Return still never reaches a past row's 再開.
    screen.detection = start::Detection::Pending;
    screen.rebuild(&mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert!(!screen.tree.is_enabled(screen.start.start_button));
    Screen::dispatch(
        &mut screen,
        UiEvent::KeyDown {
            key: noa_gpui_core::Key::Enter,
            modifiers: Default::default(),
        },
        &mut text,
    );
    assert!(
        screen.session.is_none(),
        "Return resumed a past verification"
    );
}

#[test]
fn the_start_button_and_why_it_waits_stay_in_view_in_the_smallest_window() {
    let mut screen = Verify::demo_start();
    let mut text = TextStore::new(Default::default());
    screen.detection = start::Detection::Pending;
    screen.rebuild(&mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    let window = noa_gpui_scene::Rect::new(0.0, 0.0, SMALLEST.0, SMALLEST.1);
    let button = screen.tree.window_rect(screen.start.start_button).unwrap();
    assert!(
        button.y >= 0.0 && button.bottom() <= window.bottom() + 0.5,
        "{button:?}"
    );
    let shown = labels_under(&screen.tree, screen.start.note).join("\n");
    assert!(!shown.is_empty(), "the reason it cannot start is shown");
    for id in screen.tree.children(screen.start.note) {
        let at = screen.tree.window_rect(*id).unwrap();
        assert!(at.bottom() <= window.bottom() + 0.5, "{at:?}");
    }
}

#[test]
fn a_stacked_start_view_says_a_verification_waits_to_be_resumed() {
    let mut screen = Verify::demo_start();
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, (1280.0, 800.0), &mut text);
    assert!(screen.tree.is_hidden(screen.start.resume_hint));
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert!(!screen.tree.is_hidden(screen.start.resume_hint));
    assert!(
        labels_under(&screen.tree, screen.start.resume_hint)
            .contains(&"中断した検証が 1 件あります".to_owned())
    );
    press_button_with_text(&mut screen, &Action::ShowPast, &mut text);
    let resume = screen.tree.focused().unwrap();
    assert!(matches!(
        screen.actions.iter().find(|(id, _)| *id == resume),
        Some((_, Action::ResumePast(_)))
    ));
}

#[test]
fn a_damaged_past_record_says_so_and_offers_its_folder() {
    let screen = Verify::demo_start();
    let text = labels_under(&screen.tree, screen.start.root).join("\n");
    assert!(text.contains("記録を読めません"), "{text}");
    assert!(text.contains("3 行目が壊れています"), "{text}");
    assert!(
        acts(&screen)
            .iter()
            .any(|a| matches!(a, Action::RevealPast(dir) if dir.ends_with("ver-broken")))
    );
}

#[test]
fn panel_rows_stop_at_six_and_at_two() {
    let mut screen = Verify::demo_start();
    for _ in 0..5 {
        act(&mut screen, Action::AddPanelRow);
    }
    assert_eq!(screen.start.panel.len(), 6);
    assert!(!screen.tree.is_enabled(screen.start.add_row));
    let form = start::read(&screen.tree, &screen.start);
    // New rows take the strategies nobody holds yet.
    let strategies: Vec<StrategyChoice> =
        form.panel[3..].iter().map(|r| r.strategy.clone()).collect();
    assert!(strategies.contains(&StrategyChoice::Builtin(BuiltinStrategy::E2e)));
    for _ in 0..6 {
        act(&mut screen, Action::RemovePanelRow(0));
    }
    assert_eq!(screen.start.panel.len(), MIN_PANEL);
}

#[test]
fn a_state_target_hides_the_base_and_a_custom_strategy_shows_its_text() {
    let mut screen = Verify::demo_start();
    act(&mut screen, Action::ToggleStartSettings);
    let mut text = TextStore::new(Default::default());
    let form = start::Form {
        kind: TargetKind::State,
        panel: vec![
            VerifierChoice {
                agent: AgentKind::Claude.into(),
                strategy: StrategyChoice::Custom("全ロケールで確かめる".into()),
            },
            VerifierChoice {
                agent: AgentKind::Codex.into(),
                strategy: StrategyChoice::Builtin(BuiltinStrategy::Nonfunctional),
            },
        ],
        ..start::Form::default()
    };
    start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
    let read = start::read(&screen.tree, &screen.start);
    assert_eq!(read.kind, TargetKind::State);
    assert_eq!(read.panel, form.panel);
    assert!(!screen.tree.is_hidden(screen.start.panel[0].custom));
    assert!(screen.tree.is_hidden(screen.start.panel[1].custom));
}

#[test]
fn a_refused_start_shows_why_under_the_form() {
    let (channel, link) = Channel::fake();
    let mut screen = live_ready(channel);
    // The repository is empty: refused before anything is sent.
    act(&mut screen, Action::Start);
    assert!(commands(&link).is_empty());
    assert!(!screen.starting);
    let text = labels_under(&screen.tree, screen.start.root).join("\n");
    assert!(text.contains("開始できません"), "{text}");
    let repo = temp("refused");
    let mut text = TextStore::new(Default::default());
    let form = start::Form {
        repo: repo.display().to_string(),
        criteria: "新しいタブは cwd を引き継ぐ\n\n分割も同じ\n".into(),
        ..start::Form::default()
    };
    start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
    act(&mut screen, Action::Start);
    let sent = commands(&link);
    let [
        Command::Start {
            user_criteria,
            confirm,
            max_rounds,
            ..
        },
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    assert_eq!(
        user_criteria,
        &["新しいタブは cwd を引き継ぐ", "分割も同じ"]
    );
    assert!(*confirm);
    assert_eq!(*max_rounds, 2);
    assert!(screen.starting);
    link.notices
        .send((0, "検証は git の作業ツリーでのみ行えます".into()))
        .unwrap();
    link.released.send(()).unwrap();
    screen.poll_live(&mut text);
    assert!(!screen.starting);
    assert!(!screen.tree.is_hidden(screen.start.root));
    let shown = labels_under(&screen.tree, screen.start.root).join("\n");
    assert!(
        shown.contains("検証は git の作業ツリーでのみ行えます"),
        "{shown}"
    );
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn a_pending_start_cannot_be_submitted_twice_and_a_refusal_allows_retry() {
    let (channel, link) = Channel::fake();
    let mut screen = live_ready(channel);
    let repo = temp("pending-start");
    let mut text = TextStore::new(Default::default());
    let form = start::Form {
        repo: repo.display().to_string(),
        ..start::Form::default()
    };
    start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
    act(&mut screen, Action::Start);
    act(&mut screen, Action::Start);
    let sent = commands(&link);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(matches!(sent[0], Command::Start { .. }));
    assert!(!screen.tree.is_enabled(screen.start.start_button));
    // An unrelated redraw must not re-enable the pending action.
    screen.rebuild(&mut text);
    assert!(!screen.tree.is_enabled(screen.start.start_button));
    link.notices.send((0, "開始を拒否しました".into())).unwrap();
    screen.poll_live(&mut text);
    assert!(!screen.starting);
    assert!(screen.tree.is_enabled(screen.start.start_button));
    act(&mut screen, Action::Start);
    assert!(matches!(&commands(&link)[..], [Command::Start { .. }]));
    act(&mut screen, Action::NewVerification);
    assert!(!screen.starting);
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn a_pending_resume_cannot_be_submitted_twice_or_start_another_verification() {
    let root = temp("pending-resume");
    let dir = stored_unfinished(&root);
    let (channel, link) = Channel::fake();
    let mut screen = live_ready(channel);
    act(&mut screen, Action::ResumePast(dir.clone()));
    act(&mut screen, Action::ResumePast(dir.clone()));
    act(&mut screen, Action::Start);
    assert_eq!(commands(&link), [Command::Resume { dir }]);
    assert!(screen.starting);
    assert!(!screen.tree.is_enabled(screen.start.start_button));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn reconfiguring_a_past_verification_cancels_a_pending_resume() {
    let root = temp("refill-pending-resume");
    let unfinished = stored_unfinished(&root);
    let finished = stored_demo(&root);
    let (channel, link) = Channel::fake();
    let mut screen = live_ready(channel);
    act(&mut screen, Action::ResumePast(unfinished.clone()));
    assert_eq!(commands(&link), [Command::Resume { dir: unfinished }]);
    assert!(screen.starting);
    act(&mut screen, Action::VerifyAgain(Some(finished)));
    assert_eq!(commands(&link), [Command::Leave]);
    assert!(!screen.starting);
    assert!(screen.tree.is_enabled(screen.start.start_button));
    // The old runner's late answer cannot replace the newly filled form.
    link.snapshots
        .send(snapshot(crate::demo::held(), None, 0))
        .unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(screen.session.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_demo_start_does_not_leave_the_form_waiting_for_a_runner() {
    let mut screen = Verify::demo_start();
    let repo = temp("demo-start-pending");
    let mut text = TextStore::new(Default::default());
    let form = start::Form {
        repo: repo.display().to_string(),
        ..start::Form::default()
    };
    start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
    act(&mut screen, Action::Start);
    assert!(!screen.starting);
    assert!(toasts(&screen).iter().any(|t| t.contains("デモ表示")));
    let _ = std::fs::remove_dir_all(repo);
}

/// A link-log notice after a successful open (L1-4: it never fails the
/// session) is not a start refusal, whichever channel is read first.
#[test]
fn a_link_log_notice_after_an_open_is_no_start_refusal() {
    const NOTICE: &str = "タスクとの関連を記録できません: links.jsonl.lock: Permission denied";
    for notice_first in [false, true] {
        let (channel, link) = Channel::fake();
        let mut screen = live_ready(channel);
        let repo = temp(&format!("link-notice-{notice_first}"));
        let mut text = TextStore::new(Default::default());
        let form = start::Form {
            repo: repo.display().to_string(),
            criteria: "新しいタブは cwd を引き継ぐ\n".into(),
            ..start::Form::default()
        };
        start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
        act(&mut screen, Action::Start);
        assert!(screen.starting, "notice_first={notice_first}");
        let session = snapshot(crate::demo::session(), None, 0);
        if notice_first {
            link.notices.send((0, NOTICE.into())).unwrap();
            link.snapshots.send(session).unwrap();
        } else {
            link.snapshots.send(session).unwrap();
            link.notices.send((0, NOTICE.into())).unwrap();
        }
        screen.poll_live(&mut text);
        assert!(!screen.starting, "notice_first={notice_first}");
        assert!(screen.session.is_some(), "notice_first={notice_first}");
        assert_eq!(screen.refusal, None, "notice_first={notice_first}");
        assert!(!screen.tree.is_hidden(screen.board));
        assert!(screen.tree.is_hidden(screen.start.root));
        let shown = labels_under(&screen.tree, screen.start.root).join("\n");
        assert!(!shown.contains("開始できません"), "{shown}");
        assert!(!shown.contains(NOTICE), "{shown}");
        assert!(
            toasts(&screen).iter().any(|t| t == NOTICE),
            "notice_first={notice_first}"
        );
        let _ = std::fs::remove_dir_all(repo);
    }
}

#[test]
fn the_spec_file_can_be_chosen_in_an_open_panel() {
    let mut screen = Verify::demo_start();
    act(&mut screen, Action::PickSpec);
    let asked = Screen::take_file_dialogs(&mut screen);
    assert_eq!(asked.len(), 1);
    assert!(!asked[0].save);
    let mut text = TextStore::new(Default::default());
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Opened(vec![PathBuf::from("/repo/docs/spec.md")]),
        &mut text,
    );
    assert_eq!(
        start::read(&screen.tree, &screen.start).spec,
        "/repo/docs/spec.md"
    );
    act(&mut screen, Action::PickSpec);
    let _ = Screen::take_file_dialogs(&mut screen);
    Screen::file_dialog_finished(&mut screen, FileDialogResult::Cancelled, &mut text);
    assert_eq!(
        start::read(&screen.tree, &screen.start).spec,
        "/repo/docs/spec.md"
    );
}

// ---- installed agents (as review's) ----

fn live_pending() -> (
    Verify,
    FakeLink,
    std::sync::mpsc::Sender<Installed>,
    TextStore,
) {
    let (channel, link) = Channel::fake();
    let (tx, rx) = std::sync::mpsc::channel();
    let screen = Verify::live(channel, rx);
    (screen, link, tx, TextStore::new(Default::default()))
}

fn report(
    screen: &mut Verify,
    tx: &std::sync::mpsc::Sender<Installed>,
    installed: Installed,
    text: &mut TextStore,
) {
    tx.send(installed).unwrap();
    screen.poll_live(text);
}

fn found(kinds: &[AgentKind]) -> Installed {
    Installed::Found(kinds.to_vec())
}

fn kinds_of(panel: &[VerifierChoice]) -> Vec<AgentKind> {
    panel.iter().map(|row| row.agent.kind).collect()
}

/// How many entries `popup` has, by walking down its menu with the
/// keyboard to the end.
fn menu_len(screen: &mut Verify, popup: WidgetId, text: &mut TextStore) -> usize {
    if screen.session.is_none() && screen.tree.is_hidden(popup) {
        screen.handle_action(Action::ToggleStartSettings, text);
    }
    screen.tree.set_focus(Some(popup));
    for _ in 0..AgentKind::ALL.len() + 2 {
        Screen::dispatch(
            screen,
            UiEvent::KeyDown {
                key: noa_gpui_core::Key::ArrowDown,
                modifiers: Default::default(),
            },
            text,
        );
    }
    screen.tree.get::<PopUpButton>(popup).unwrap().selected() + 1
}

fn press_down(screen: &mut Verify, popup: WidgetId, text: &mut TextStore) {
    if screen.session.is_none() && screen.tree.is_hidden(popup) {
        screen.handle_action(Action::ToggleStartSettings, text);
    }
    screen.tree.set_focus(Some(popup));
    Screen::dispatch(
        screen,
        UiEvent::KeyDown {
            key: noa_gpui_core::Key::ArrowDown,
            modifiers: Default::default(),
        },
        text,
    );
}

/// A form that passes the start checks (an existing folder).
fn startable_form(repo: &Path) -> start::Form {
    start::Form {
        repo: repo.display().to_string(),
        ..start::Form::default()
    }
}

#[test]
fn the_start_button_waits_for_the_installed_check() {
    let repo = temp("waits");
    let (mut screen, link, tx, mut text) = live_pending();
    let start_button = screen.start.start_button;
    assert!(!screen.tree.is_enabled(start_button));
    start::fill(
        &mut screen.tree,
        &mut screen.start,
        &startable_form(&repo),
        &mut text,
    );
    act(&mut screen, Action::Start);
    assert!(commands(&link).is_empty());
    assert!(!screen.starting);
    report(&mut screen, &tx, found(&[AgentKind::Codex]), &mut text);
    assert!(screen.tree.is_enabled(start_button));
    start::fill(
        &mut screen.tree,
        &mut screen.start,
        &startable_form(&repo),
        &mut text,
    );
    act(&mut screen, Action::Start);
    assert!(matches!(&commands(&link)[..], [Command::Start { .. }]));
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn the_start_button_stays_off_when_no_agent_is_installed() {
    let (mut screen, link, tx, mut text) = live_pending();
    report(&mut screen, &tx, found(&[]), &mut text);
    assert!(!screen.tree.is_enabled(screen.start.start_button));
    assert_eq!(
        screen.detection.blocked_reason(),
        "claude / codex / agy のいずれもログインシェルの PATH に見つかりません"
    );
    act(&mut screen, Action::Start);
    assert!(commands(&link).is_empty());
}

#[test]
fn an_unknown_check_offers_every_kind_and_allows_starting() {
    let (mut screen, _link, tx, mut text) = live_pending();
    report(
        &mut screen,
        &tx,
        Installed::Unknown("zsh".into()),
        &mut text,
    );
    assert!(screen.tree.is_enabled(screen.start.start_button));
    assert_eq!(screen.start.kinds(), AgentKind::ALL);
    let (judge, row) = (screen.start.judge, screen.start.panel[0].kind);
    assert_eq!(
        menu_len(&mut screen, judge, &mut text),
        AgentKind::ALL.len()
    );
    assert_eq!(menu_len(&mut screen, row, &mut text), AgentKind::ALL.len());
}

#[test]
fn menus_offer_only_the_installed_kinds_and_map_by_position() {
    let repo = temp("menus");
    let (mut screen, link, tx, mut text) = live_pending();
    report(
        &mut screen,
        &tx,
        found(&[AgentKind::Codex, AgentKind::Agy]),
        &mut text,
    );
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.judge.kind, AgentKind::Codex);
    assert_eq!(kinds_of(&form.panel), [AgentKind::Codex, AgentKind::Agy]);
    let (judge, row) = (screen.start.judge, screen.start.panel[1].kind);
    assert_eq!(menu_len(&mut screen, judge, &mut text), 2);
    assert_eq!(menu_len(&mut screen, row, &mut text), 2);
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.judge.kind, AgentKind::Agy);
    assert_eq!(form.panel[1].agent.kind, AgentKind::Agy);
    act(&mut screen, Action::AddPanelRow);
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.panel[2].agent.kind, AgentKind::Agy);
    let mut started = startable_form(&repo);
    started.judge = AgentKind::Codex.into();
    started.panel = form.panel.clone();
    start::fill(&mut screen.tree, &mut screen.start, &started, &mut text);
    act(&mut screen, Action::Start);
    let Some(Command::Start { judge, panel, .. }) = commands(&link).into_iter().next() else {
        panic!("not started");
    };
    assert_eq!(judge.kind, AgentKind::Codex);
    assert!(
        kinds_of(&panel)
            .iter()
            .all(|k| [AgentKind::Codex, AgentKind::Agy].contains(k))
    );
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn a_report_after_the_form_was_changed_keeps_what_is_left_and_says_what_went() {
    let (mut screen, _link, tx, mut text) = live_pending();
    let judge = screen.start.judge;
    press_down(&mut screen, judge, &mut text);
    assert_eq!(
        start::read(&screen.tree, &screen.start).judge.kind,
        AgentKind::Codex
    );
    report(
        &mut screen,
        &tx,
        found(&[AgentKind::Claude, AgentKind::Agy]),
        &mut text,
    );
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.judge.kind, AgentKind::Claude, "codex is not installed");
    assert!(kinds_of(&form.panel).iter().all(|k| *k != AgentKind::Codex));
    assert!(form.panel.len() >= MIN_PANEL);
    assert!(
        toasts(&screen)
            .iter()
            .any(|t| t.contains("インストールされていないため除外: codex"))
    );
}

#[test]
fn a_new_verification_starts_from_the_installed_kinds() {
    let (mut screen, _link, tx, mut text) = live_pending();
    report(&mut screen, &tx, found(&[AgentKind::Codex]), &mut text);
    act(&mut screen, Action::NewVerification);
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.judge.kind, AgentKind::Codex);
    assert_eq!(kinds_of(&form.panel), [AgentKind::Codex, AgentKind::Codex]);
}

#[test]
fn a_past_verification_whose_agent_is_gone_says_so_instead_of_resuming() {
    let root = temp("gone");
    let dir = stored_unfinished(&root);
    let session = store::read_session(&dir).unwrap();
    let (mut screen, link, tx, mut text) = live_pending();
    act(&mut screen, Action::ResumePast(dir.clone()));
    assert!(commands(&link).is_empty(), "still checking");
    report(&mut screen, &tx, found(&[AgentKind::Claude]), &mut text);
    act(&mut screen, Action::ResumePast(dir.clone()));
    assert!(commands(&link).is_empty());
    assert!(
        screen
            .detection
            .resume_blocker(&session)
            .is_some_and(|why| why.contains("codex"))
    );
    screen.detection = start::Detection::all_installed();
    act(&mut screen, Action::ResumePast(dir.clone()));
    assert_eq!(commands(&link), [Command::Resume { dir }]);
    let _ = std::fs::remove_dir_all(root);
}

// ---- the board ----

#[test]
fn ac22_the_matrix_shows_the_latest_result_per_cell_with_rerun_and_cross_check_marks() {
    let mut screen = Verify::demo();
    assert_eq!(screen.tab, CenterTab::Criteria);
    let shown = labels_under(&screen.tree, screen.center_host);
    // claude / codex / claude-2 on AC-1, then the ruling.
    let at = shown.iter().position(|l| l == "AC-1").unwrap();
    let row: Vec<&String> = shown[at..].iter().take(12).collect();
    assert_eq!(
        row,
        [
            "AC-1",
            "必須",
            "新しいタブはフォーカス中のペインの作業ディレクトリで開く",
            "✗ 失敗",
            "↻ 再実行一致",
            "✗ 失敗",
            "↻ 再実行一致",
            "⇄✓ 追試で再現",
            "✓ 成功",
            "≠ 再実行相違",
            "⇄✗ 再現せず",
            "不合格"
        ],
        "{shown:#?}"
    );
    // AC-5: claude's latest is its round-2 update, not its R1 not_tested.
    let at = shown.iter().position(|l| l == "AC-5").unwrap();
    assert_eq!(
        shown[at + 3..at + 9],
        [
            "✓ 成功",
            "↻ 再実行一致",
            "✓ 成功",
            "↻ 再実行一致",
            "⇄✓ 追試で再現",
            "⊘ 実行不能"
        ]
    );
    // A click on a row selects its criterion; the thread follows.
    let row = widget_for(&screen, &Action::SelectCriterion(Some("AC-1".into()))).unwrap();
    assert!(
        screen
            .tree
            .get::<noa_gpui_core::widgets::Pressable>(row)
            .is_some()
    );
    act(&mut screen, Action::SelectCriterion(Some("AC-1".into())));
    assert_eq!(screen.selected, Some(Selected::Criterion("AC-1".into())));
    let thread = all_text(&screen);
    assert!(thread.contains("基準 AC-1"), "{thread}");
    assert!(thread.contains("判定の履歴"), "{thread}");
    // Pressed again, the selected row lets it go.
    assert!(acts(&screen).contains(&Action::SelectCriterion(None)));
    act(&mut screen, Action::SelectCriterion(None));
    assert_eq!(screen.selected, None);
}

#[test]
fn ac22_a_cross_check_on_an_earlier_result_marks_not_the_latest_one() {
    use verify::model::types::{CriterionResult, CrossCheck, CrossOutcome, Outcome, Subject};
    let mut session = crate::demo::session();
    let (claude, codex) = (PartId::new("claude"), PartId::new("codex"));
    let result = |round, outcome| CriterionResult {
        round,
        part: claude.clone(),
        criterion: "AC-1".into(),
        outcome,
        note: String::new(),
        evidence: Vec::new(),
    };
    // claude failed AC-1 in R1 and passed it in R2; codex's R2 check is
    // about the R1 fail, the result its brief named.
    session.results = vec![result(1, Outcome::Fail), result(2, Outcome::Pass)];
    session.cross_checks = vec![CrossCheck {
        round: 2,
        by: codex,
        subject: Subject::Result {
            part: claude.clone(),
            criterion: "AC-1".into(),
        },
        outcome: CrossOutcome::Reproduced,
        note: String::new(),
        evidence: Vec::new(),
    }];
    assert_eq!(matrix::cell(&session, &claude, "AC-1").lines(), ["✓ 成功"]);
    // A check of R3 is about the R2 pass, the result the cell shows.
    session.cross_checks[0].round = 3;
    assert_eq!(
        matrix::cell(&session, &claude, "AC-1").lines(),
        ["✓ 成功", "⇄✓ 追試で再現"]
    );
}

#[test]
fn the_demo_says_so_where_a_live_window_shows_its_link_to_noa() {
    for screen in [Verify::demo(), Verify::demo_start(), Verify::demo_held()] {
        let status = labels_under(&screen.tree, screen.status_leading);
        assert_eq!(
            status[..2],
            ["デモ", "実エージェントは起動しません"],
            "{status:?}"
        );
        assert!(!status.iter().any(|t| t.starts_with("Noa ")), "{status:?}");
    }
    let (screen, _link) = live_with(crate::demo::held());
    let status = labels_under(&screen.tree, screen.status_leading);
    assert_eq!(status[0], "Noa 接続中", "{status:?}");
    assert!(!status.contains(&"デモ".to_owned()), "{status:?}");
}

#[test]
fn the_header_band_names_the_screen_and_what_it_verifies() {
    let start = Verify::demo_start();
    let band = labels_under(&start.tree, start.header_host);
    assert_eq!(band[..2], ["Verify", "新しい検証"], "{band:?}");
    let done = Verify::demo();
    let band = labels_under(&done.tree, done.header_host);
    let session = done.session.as_ref().unwrap();
    assert_eq!(
        band[..2],
        ["Verify", session.manifest.label.as_str()],
        "{band:?}"
    );
    assert!(band.contains(&"総合判定: 不合格".to_owned()), "{band:?}");
}

/// `is_default` has no accessor in noa-gpui 0.4.0; its `Debug` output is
/// where it shows.
fn filled(button: &Button) -> bool {
    format!("{button:?}").contains("is_default: true")
}

#[test]
fn a_failed_verdict_fills_its_first_blocker_and_return_keeps_the_selection() {
    let mut screen = Verify::demo();
    let blockers: Vec<(String, bool)> = screen
        .actions
        .iter()
        .filter(|(_, a)| matches!(a, Action::InspectCriterion(_) | Action::InspectDefect(_)))
        .filter_map(|(id, _)| screen.tree.get::<Button>(*id))
        .map(|b| (b.label().to_owned(), filled(b)))
        .collect();
    assert_eq!(
        blockers,
        [
            ("AC-1 を確認".to_owned(), true),
            ("D1 を確認".to_owned(), false)
        ]
    );
    assert_eq!(screen.tree.focused(), None);
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert_eq!(screen.selected, None, "Return without focus moves nothing");
    press_button(&mut screen, &Action::InspectCriterion("AC-1".into()));
    assert_eq!(
        screen.selected,
        Some(Selected::Criterion("AC-1".into())),
        "pressed on purpose, it still inspects AC-1"
    );
}

#[test]
fn the_status_bar_and_the_header_fit_the_smallest_window_in_every_state() {
    for mut screen in [
        Verify::demo(),
        Verify::demo_start(),
        Verify::demo_held(),
        Verify::demo_criteria(),
    ] {
        lay_out(&mut screen, SMALLEST);
        for host in [screen.status_trailing, screen.header_host] {
            let right = screen.tree.window_rect(host).unwrap().right();
            assert!(right <= SMALLEST.0, "{right} past {}", SMALLEST.0);
        }
        for action in [Action::Close, Action::Continue, Action::VerifyAgain(None)] {
            if let Some(id) = widget_for(&screen, &action)
                && screen.focus_scope(id) == screen.status_trailing
            {
                let rect = screen.tree.window_rect(id).unwrap();
                assert!(
                    rect.right() <= SMALLEST.0,
                    "{action:?} ends or advances the verification, yet reaches {rect:?}"
                );
            }
        }
    }
}

#[test]
fn round_hold_is_a_labelled_switch_that_sends_its_new_state() {
    let (mut screen, link) = live_with(crate::demo::held());
    let id = widget_for(&screen, &Action::SetHold(false)).expect("the hold switch");
    assert!(screen.tree.get::<Switch>(id).expect("a switch").is_on());
    let strip = labels_under(&screen.tree, screen.progress_host);
    assert!(
        strip.contains(&"ラウンドごとに停止".to_owned()),
        "{strip:?}"
    );
    assert!(
        screen
            .tree
            .accessible_label(id)
            .is_some_and(|label| label.starts_with("ラウンドごとに停止: オン")),
        "{:?}",
        screen.tree.accessible_label(id)
    );
    screen.tree.set_focus(Some(id));
    press(&mut screen, noa_gpui_core::Key::Space);
    press(&mut screen, noa_gpui_core::Key::Space);
    assert_eq!(
        commands(&link),
        [
            Command::SetHold { hold: false },
            Command::SetHold { hold: true }
        ],
        "flipped back before the runner answers, each press sends what the switch shows"
    );
}

fn toast_rects(screen: &Verify) -> Vec<noa_gpui_scene::Rect> {
    let mut out = Vec::new();
    let mut stack: Vec<WidgetId> = screen.tree.overlays().collect();
    while let Some(id) = stack.pop() {
        if screen.tree.get::<Toast>(id).is_some() {
            out.push(screen.tree.window_rect(id).unwrap());
        }
        stack.extend(screen.tree.children(id).iter().rev());
    }
    out
}

#[test]
fn a_refusal_toast_leaves_the_round_controls_uncovered() {
    for size in [(1372.0, 888.0), (1280.0, 800.0), (720.0, 640.0)] {
        let mut screen = Verify::demo_held();
        let mut text = TextStore::new(Default::default());
        lay_out_with_text(&mut screen, size, &mut text);
        screen.handle_action(Action::SetHold(false), &mut text);
        lay_out_with_text(&mut screen, size, &mut text);
        let toasts = toast_rects(&screen);
        assert_eq!(toasts.len(), 1, "{size:?}");
        let controls = [Action::SetHold(false), Action::Continue];
        for action in &controls {
            let id = widget_for(&screen, action).unwrap();
            let rect = screen.tree.window_rect(id).unwrap();
            assert!(
                !toasts[0].intersects(&rect),
                "{size:?}: the toast {:?} covers {action:?} at {rect:?}",
                toasts[0]
            );
        }
    }
}

#[test]
fn a_refused_hold_puts_the_switch_back_to_the_sessions_setting() {
    let mut screen = Verify::demo_held();
    let hold = Action::SetHold(false);
    let id = widget_for(&screen, &hold).unwrap();
    screen.tree.set_focus(Some(id));
    press(&mut screen, noa_gpui_core::Key::Space);
    assert!(toasts(&screen).iter().any(|t| t.contains("デモ表示")));
    let id = widget_for(&screen, &hold).unwrap();
    assert!(screen.tree.get::<Switch>(id).unwrap().is_on());
    assert_eq!(screen.tree.focused(), Some(id));
    press(&mut screen, noa_gpui_core::Key::Space);
    let id = widget_for(&screen, &hold).unwrap();
    assert!(
        screen.tree.get::<Switch>(id).unwrap().is_on(),
        "refused again, it stays on the session's setting"
    );
    let refusals = toasts(&screen)
        .iter()
        .filter(|t| t.contains("デモ表示"))
        .count();
    assert_eq!(refusals, 2);
}

fn hold_shown(screen: &Verify) -> bool {
    let switch = screen
        .actions
        .iter()
        .find(|(_, action)| matches!(action, Action::SetHold(_)))
        .map(|(id, _)| *id)
        .unwrap();
    let on = screen.tree.get::<Switch>(switch).unwrap().is_on();
    assert_eq!(
        screen.tree.accessible_label(switch).as_deref(),
        Some(super::board::hold_switch_label(on)),
        "the label reads what the switch shows"
    );
    on
}

#[test]
fn the_hold_switch_reads_out_the_state_it_shows_before_the_runner_answers() {
    for hold in [true, false] {
        let mut session = crate::demo::held();
        session.hold = hold;
        let (mut screen, _link) = live_with(session);
        let id = widget_for(&screen, &Action::SetHold(!hold)).unwrap();
        screen.tree.set_focus(Some(id));
        press(&mut screen, noa_gpui_core::Key::Space);
        let shown = screen.tree.get::<Switch>(id).unwrap().is_on();
        assert_eq!(shown, !hold, "the switch shows the change asked for");
        let said = if shown {
            "ラウンドごとに停止: オン"
        } else {
            "ラウンドごとに停止: オフ"
        };
        assert!(
            screen
                .tree
                .accessible_label(id)
                .is_some_and(|label| label.starts_with(said)),
            "shows {shown}, reads {:?}",
            screen.tree.accessible_label(id)
        );
    }
}

#[test]
fn a_hold_change_the_runner_answers_without_shows_the_sessions_hold_again() {
    let held = crate::demo::held();
    let hold = held.hold;
    let (mut screen, link) = live_with(held.clone());
    let mut text = TextStore::new(Default::default());
    let id = widget_for(&screen, &Action::SetHold(!hold)).unwrap();
    screen.tree.set_focus(Some(id));
    press(&mut screen, noa_gpui_core::Key::Space);
    assert_eq!(hold_shown(&screen), !hold, "it shows the change asked for");
    link.notices
        .send((0, "検証が始まっていません".to_owned()))
        .unwrap();
    screen.poll_live(&mut text);
    assert_eq!(hold_shown(&screen), hold, "a refusal notice alone");

    press(&mut screen, noa_gpui_core::Key::Space);
    assert_eq!(hold_shown(&screen), !hold);
    link.snapshots.send(snapshot(held, None, 0)).unwrap();
    screen.poll_live(&mut text);
    assert_eq!(hold_shown(&screen), hold, "a snapshot that kept the hold");
}

fn tags_under(tree: &UiTree, root: WidgetId) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(tag) = tree.get::<Tag>(id) {
            out.push(tag.text().to_owned());
        }
        stack.extend(tree.children(id).iter().rev());
    }
    out
}

#[test]
fn briefs_in_progress_or_done_read_as_quiet_words_and_a_failure_as_a_tag() {
    let done = Verify::demo();
    assert!(!tags_under(&done.tree, done.left_host).contains(&"提出済".to_owned()));
    assert!(labels_under(&done.tree, done.left_host).contains(&"提出済".to_owned()));
    let confirming = Verify::demo_criteria();
    assert!(!tags_under(&confirming.tree, confirming.left_host).contains(&"待機中".to_owned()));
    assert!(labels_under(&confirming.tree, confirming.left_host).contains(&"待機中".to_owned()));
    let mut session = crate::demo::held();
    let round = session.rounds.last_mut().unwrap();
    round.briefs[0].receipt.failed = Some("pane gone".into());
    let (failed, _link) = live_with(session);
    assert!(tags_under(&failed.tree, failed.left_host).contains(&"失敗".to_owned()));
}

#[test]
fn a_long_agent_setup_wraps_its_receipt_inside_the_card() {
    let mut session = crate::demo::held();
    session.verifiers[1].setup = verify::model::types::AgentSetup {
        model: Some("gpt-6.2-sol-with-a-very-long-model-name".into()),
        effort: Some("xhigh".into()),
    };
    let (mut screen, _link) = live_with(session);
    lay_out(&mut screen, (1440.0, 900.0));
    assert_eq!(cut_off(&screen, screen.left_host), vec![]);
}

const LARGE_TEXT_CHILD: &str = "NOA_VERIFY_LARGE_TEXT_CHILD";

#[test]
fn every_column_of_six_verifiers_fits_at_150_percent_in_every_width() {
    const NAME: &str =
        "ui::tests::every_column_of_six_verifiers_fits_at_150_percent_in_every_width";
    if std::env::var_os(LARGE_TEXT_CHILD).is_none() {
        let settings = temp("large-text").join("appearance.json");
        std::fs::write(
            &settings,
            r#"{"schema_version":1,"appearance":"dark","font_scale":1.5,"density":"standard"}"#,
        )
        .unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--test-threads=1"])
            .env(LARGE_TEXT_CHILD, "1")
            .env("NOA_WIDGET_APPEARANCE_FILE", &settings)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    assert_eq!(crate::appearance::font(1.0), 1.5);
    let mut session = crate::demo::session();
    let model = session.verifiers[0].clone();
    for n in session.verifiers.len() + 1..=6 {
        let mut more = model.clone();
        more.id = PartId::new(&format!("claude-{n}"));
        session.verifiers.push(more);
    }
    let (mut screen, _link) = live_with(session);
    let widths = (SMALLEST.0 as u32..=1400)
        .step_by(20)
        .chain([1151, 1152, 1153, 1180]);
    let mut text = TextStore::new(Default::default());
    for width in widths {
        lay_out_with_text(&mut screen, (width as f32, SMALLEST.1), &mut text);
        assert_eq!(cut_off(&screen, screen.center_host), vec![], "{width} px");
        let shown = labels_under(&screen.tree, screen.center_host);
        assert!(
            shown.contains(&"claude-6".to_owned()),
            "{width} px: {shown:?}"
        );
        assert!(shown.contains(&"判定".to_owned()), "{width} px: {shown:?}");
        assert_eq!(
            ids_past_their_column(&screen),
            Vec::<String>::new(),
            "{width} px"
        );
    }
}

/// Where the grid's verifier cells crowd each other at `width`: a cell's
/// lines within a visible gap of the next column's, or a line broken
/// inside a word. Empty in the stacked form.
fn crowded_cells(screen: &mut Verify, width: f32, text: &mut TextStore) -> Vec<String> {
    lay_out_with_text(screen, (width, 800.0), text);
    if !screen.matrix_grid {
        return Vec::new();
    }
    let mut out = Vec::new();
    let one_line = crate::appearance::font(12.0) * 2.4;
    let gap = crate::appearance::space(6.0);
    let mut rows: std::collections::BTreeMap<String, Vec<noa_gpui_scene::Rect>> =
        Default::default();
    for (id, action) in &screen.actions {
        let Action::ShowResultEvidence(part, criterion) = action else {
            continue;
        };
        let Some(rect) = screen.tree.window_rect(*id) else {
            continue;
        };
        rows.entry(criterion.clone()).or_default().push(rect);
        for line in screen.tree.children(*id) {
            if let Some(label) = screen.tree.get::<Label>(*line)
                && screen.tree.window_rect(*line).unwrap().height > one_line
            {
                out.push(format!(
                    "{width}: {criterion} {part} wraps {}",
                    label.text()
                ));
            }
        }
    }
    for (criterion, mut cells) in rows {
        cells.sort_by(|a, b| a.x.total_cmp(&b.x));
        for pair in cells.windows(2) {
            if pair[1].x - pair[0].right() < gap {
                out.push(format!(
                    "{width}: {criterion} {:?} touches {:?}",
                    pair[0], pair[1]
                ));
            }
        }
    }
    out
}

#[test]
fn neighbouring_verifier_columns_keep_a_gap_or_stack() {
    let (mut screen, _link) = live_with(crate::demo::session());
    let mut text = TextStore::new(Default::default());
    for width in (SMALLEST.0 as u32..=1440).step_by(20) {
        assert_eq!(
            crowded_cells(&mut screen, width as f32, &mut text),
            Vec::<String>::new()
        );
    }
}

#[test]
fn at_150_percent_neighbouring_verifier_columns_keep_a_gap_or_stack() {
    if !at_large_text("ui::tests::at_150_percent_neighbouring_verifier_columns_keep_a_gap_or_stack")
    {
        return;
    }
    let (mut screen, _link) = live_with(crate::demo::session());
    let mut text = TextStore::new(Default::default());
    let mut grids = 0;
    for width in (SMALLEST.0 as u32..=1600).step_by(20) {
        assert_eq!(
            crowded_cells(&mut screen, width as f32, &mut text),
            Vec::<String>::new()
        );
        grids += usize::from(screen.matrix_grid);
    }
    // Wide enough, it is still a grid.
    assert!(grids > 0);
}

#[test]
fn at_150_percent_the_image_comparison_and_why_it_is_off_stay_whole_in_every_width() {
    if !at_large_text(
        "ui::tests::at_150_percent_the_image_comparison_and_why_it_is_off_stay_whole_in_every_width",
    ) {
        return;
    }
    let mut screen = Verify::demo().with_view(Some(CenterTab::Evidence), None);
    let mut text = TextStore::new(Default::default());
    for width in (SMALLEST.0 as u32..=1440).step_by(20) {
        lay_out_with_text(&mut screen, (width as f32, 800.0), &mut text);
        let pane = screen.tree.window_rect(screen.center_host).unwrap();
        let compare = widget_for(&screen, &Action::PreviewImages).unwrap();
        let button = screen.tree.window_rect(compare).unwrap();
        assert!(
            button.x >= pane.x - 0.5 && button.right() <= pane.right() + 0.5,
            "{width} px: {button:?} in {pane:?}"
        );
        let cut: Vec<String> = cut_off(&screen, screen.center_host)
            .into_iter()
            .map(|id| {
                let rect = screen.tree.window_rect(id).unwrap();
                let what = labels_under(&screen.tree, id).join(" ");
                format!("{what} {rect:?} past {}", pane.right())
            })
            .collect();
        assert_eq!(cut, Vec::<String>::new(), "{width} px");
        let shown = labels_under(&screen.tree, screen.center_host);
        assert!(
            shown
                .iter()
                .any(|l| l.starts_with("保存済みの検証でのみ比較できます")),
            "{width} px: {shown:?}"
        );
    }
}

/// The labels under `root` drawn on one line wider than their box: their
/// text runs past what holds them. Measured at the note size, the smallest
/// a label has, so a label named here is past its box at any size; one
/// that ends in … (truncated) is not.
fn overflowing_labels(screen: &Verify, root: WidgetId) -> Vec<String> {
    let natural = |label: &str| {
        let mut tree = UiTree::new();
        let row = tree.insert(None, Container::row());
        let id = tree.insert(Some(row), crate::chrome::text::Text::Note.label(label));
        tree.prepare(
            noa_gpui_scene::Size::new(100_000.0, 200.0),
            &mut TextStore::new(Default::default()),
        );
        tree.window_rect(id).unwrap().width
    };
    let one_line = crate::chrome::text::Text::Note.size() * 1.9;
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if screen.tree.is_hidden(id) {
            continue;
        }
        stack.extend_from_slice(screen.tree.children(id));
        if let (Some(label), Some(rect)) =
            (screen.tree.get::<Label>(id), screen.tree.window_rect(id))
            && label.shown_text() == label.text()
            && rect.height < one_line
            && natural(label.text()) > rect.width + 1.0
        {
            out.push(format!("{} {rect:?}", label.text()));
        }
    }
    out
}

#[test]
fn at_150_percent_the_start_view_stays_inside_the_smallest_window() {
    if !at_large_text("ui::tests::at_150_percent_the_start_view_stays_inside_the_smallest_window") {
        return;
    }
    let mut screen = Verify::demo_start();
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(
        overflowing_labels(&screen, screen.start.root),
        Vec::<String>::new()
    );
}

/// Runs the test `name` again in a child process whose saved text scale is
/// 150 % (the scale is read once per process); `true` in that child.
fn at_large_text(name: &str) -> bool {
    if std::env::var_os(LARGE_TEXT_CHILD).is_some() {
        assert_eq!(crate::appearance::font(1.0), 1.5);
        return true;
    }
    let settings = temp(&format!("large-{}", name.len())).join("appearance.json");
    std::fs::write(
        &settings,
        r#"{"schema_version":1,"appearance":"dark","font_scale":1.5,"density":"standard"}"#,
    )
    .unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1"])
        .env(LARGE_TEXT_CHILD, "1")
        .env("NOA_WIDGET_APPEARANCE_FILE", &settings)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    false
}

#[test]
fn at_150_percent_the_smallest_window_shows_the_criteria_to_confirm() {
    if !at_large_text("ui::tests::at_150_percent_the_smallest_window_shows_the_criteria_to_confirm")
    {
        return;
    }
    let (mut screen, _link) = live_with(crate::demo::criteria_held());
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    // The composer gives its room to the criteria, its draft kept.
    assert!(screen.pane_short);
    assert!(!screen.tree.is_hidden(screen.composer.unfold));
    let center = screen.tree.window_rect(screen.center_host).unwrap();
    assert!(center.height >= 160.0, "{center:?}");
    let first = screen.tree.parent(screen.editor.rows[0].statement).unwrap();
    let card = screen.tree.window_rect(first).unwrap();
    assert!(
        card.y + 40.0 < center.bottom(),
        "AC-1 starts at {card:?}, under the pane {center:?}"
    );
    // One line of status, the start of the verification on it.
    let start = screen
        .actions
        .iter()
        .find(|(id, a)| {
            *a == Action::StartVerify && screen.focus_scope(*id) == screen.status_trailing
        })
        .map(|(id, _)| *id)
        .expect("検証を開始 in the status bar");
    let bar = screen.tree.parent(screen.status_trailing).unwrap();
    let bar = screen.tree.window_rect(bar).unwrap();
    let button = screen.tree.window_rect(start).unwrap();
    assert!(
        button.y >= bar.y - 0.5 && button.bottom() <= bar.bottom() + 0.5,
        "{button:?} in {bar:?}"
    );
    assert!(bar.bottom() <= SMALLEST.1 + 0.5);
    // Unfolding focuses the field; folding keeps the draft and says so.
    press_button_with_text(&mut screen, &Action::OpenComposer(true), &mut text);
    assert_eq!(screen.tree.focused(), Some(screen.composer.area));
    screen
        .tree
        .update::<TextArea, _>(screen.composer.area, |a, cx| {
            a.set_text(cx, "AC-2 は Linux でも")
        });
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    press_button_with_text(&mut screen, &Action::OpenComposer(false), &mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(screen.tree.focused(), Some(screen.composer.unfold));
    assert_eq!(
        composer::text(&screen.tree, &screen.composer),
        "AC-2 は Linux でも"
    );
    let folded = labels_under(&screen.tree, screen.composer.root);
    assert!(
        folded.contains(&"下書きがあります".to_owned()),
        "{folded:?}"
    );
}

#[test]
fn a_statement_wraps_across_its_card_and_return_breaks_no_line() {
    let (mut screen, _link) = live_with(crate::demo::criteria_held());
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    let statement = screen.editor.rows[0].statement;
    let card = screen.tree.parent(statement).unwrap();
    let (field, card) = (
        screen.tree.window_rect(statement).unwrap(),
        screen.tree.window_rect(card).unwrap(),
    );
    assert!(field.width > card.width - 40.0, "{field:?} in {card:?}");
    let before = screen
        .tree
        .get::<TextArea>(statement)
        .unwrap()
        .text()
        .to_owned();
    screen.tree.set_focus(Some(statement));
    Screen::dispatch(
        &mut screen,
        UiEvent::KeyDown {
            key: noa_gpui_core::Key::Enter,
            modifiers: Default::default(),
        },
        &mut text,
    );
    let after = screen.tree.get::<TextArea>(statement).unwrap().text();
    assert_eq!(after, before);
    assert!(screen.session.as_ref().unwrap().rounds.is_empty());
}

#[test]
fn at_150_percent_the_smallest_window_folds_the_defect_filters_over_the_list() {
    if !at_large_text(
        "ui::tests::at_150_percent_the_smallest_window_folds_the_defect_filters_over_the_list",
    ) {
        return;
    }
    let mut screen = Verify::demo().with_view(Some(CenterTab::Defects), None);
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert!(screen.pane_short);
    assert!(
        !acts(&screen)
            .iter()
            .any(|a| matches!(a, Action::ToggleSeverity(_)))
    );
    let center = screen.tree.window_rect(screen.center_host).unwrap();
    let first = widget_for(&screen, &Action::SelectDefect(Some("D1".into()))).unwrap();
    let card = screen.tree.window_rect(first).unwrap();
    assert!(
        card.y + 40.0 < center.bottom(),
        "D1 at {card:?} under {center:?}"
    );
    press_button_with_text(&mut screen, &Action::OpenFilters(true), &mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert!(
        acts(&screen)
            .iter()
            .any(|a| matches!(a, Action::ToggleSeverity(_)))
    );
    assert_eq!(
        screen.tree.focused(),
        widget_for(&screen, &Action::OpenFilters(false))
    );
}

#[test]
fn a_folded_filter_panel_is_named_with_what_it_filters() {
    let mut text = TextStore::new(Default::default());
    for (tab, subject) in [
        (CenterTab::Evidence, "証跡"),
        (CenterTab::Defects, "不具合"),
    ] {
        let mut screen = Verify::demo().with_view(Some(tab), None);
        lay_out_with_text(&mut screen, (720.0, 420.0), &mut text);
        assert!(screen.pane_short);
        let open = widget_for(&screen, &Action::OpenFilters(true)).unwrap();
        assert_eq!(
            screen.tree.accessible_label(open),
            Some(format!("{subject}の絞り込み条件を開く").as_str())
        );
        press_button_with_text(&mut screen, &Action::OpenFilters(true), &mut text);
        let close = widget_for(&screen, &Action::OpenFilters(false)).unwrap();
        assert_eq!(
            screen.tree.accessible_label(close),
            Some(format!("{subject}の絞り込み条件を閉じる").as_str())
        );
    }
}

#[test]
fn a_tall_pane_keeps_the_whole_composer() {
    let mut screen = Verify::demo_held();
    lay_out(&mut screen, SMALLEST);
    assert!(!screen.pane_short);
    assert!(!screen.tree.is_hidden(screen.composer.area));
    assert!(screen.tree.is_hidden(screen.composer.fold));
}

fn ids_past_their_column(screen: &Verify) -> Vec<String> {
    let ids: Vec<&str> = screen
        .session
        .as_ref()
        .unwrap()
        .criteria
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    let mut out = Vec::new();
    let mut stack = vec![screen.center_host];
    while let Some(id) = stack.pop() {
        stack.extend_from_slice(screen.tree.children(id));
        let Some(label) = screen.tree.get::<Label>(id) else {
            continue;
        };
        if !ids.contains(&label.text()) {
            continue;
        }
        let column = (0..3).try_fold(id, |at, _| screen.tree.parent(at)).unwrap();
        let right = |id| screen.tree.window_rect(id).unwrap().right();
        if right(id) > right(column) + 0.5 {
            out.push(label.text().to_owned());
        }
    }
    out
}

fn settles(screen: &mut Verify, size: (f32, f32), text: &mut TextStore, case: &str) {
    let viewport = noa_gpui_scene::Size::new(size.0, size.1);
    let mut changed = 0;
    while Screen::prepare(screen, viewport, text) {
        changed += 1;
        assert!(changed < 5, "{case} at {size:?} never settles");
    }
    assert!(!screen.tree.wants_animation_frame(), "{case} at {size:?}");
    assert!(
        !Screen::prepare(screen, viewport, text),
        "{case} at {size:?}"
    );
}

#[test]
fn prepare_settles_when_nothing_changes() {
    let tabs = [
        CenterTab::Criteria,
        CenterTab::Evidence,
        CenterTab::Gallery,
        CenterTab::Defects,
        CenterTab::Report,
    ];
    let mut cases: Vec<(String, Verify)> = vec![
        ("start".into(), Verify::demo_start()),
        ("held".into(), Verify::demo_held()),
        ("criteria".into(), Verify::demo_criteria()),
        (
            "criterion".into(),
            Verify::demo().with_view(None, Some("AC-2".into())),
        ),
    ];
    cases.extend(tabs.iter().map(|tab| {
        (
            format!("{tab:?}"),
            Verify::demo().with_view(Some(*tab), None),
        )
    }));
    for (case, mut screen) in cases {
        let mut text = TextStore::new(Default::default());
        for size in [(1440.0, 900.0), (1280.0, 800.0), (1180.0, 640.0), SMALLEST] {
            settles(&mut screen, size, &mut text, &case);
            if size == SMALLEST && screen.session.is_some() {
                for pane in 0..3 {
                    choose_with_text(&mut screen, &Action::CompactPane(pane), &mut text);
                    settles(&mut screen, size, &mut text, &format!("{case} pane {pane}"));
                }
            }
        }
    }
}

#[test]
fn the_matrix_and_the_criteria_tab_fit_the_smallest_window() {
    for mut screen in [Verify::demo(), Verify::demo_held(), Verify::demo_criteria()] {
        lay_out(&mut screen, SMALLEST);
        assert_eq!(cut_off(&screen, screen.center_host), vec![]);
        assert_eq!(cut_off(&screen, screen.progress_host), vec![]);
        assert_eq!(cut_off(&screen, screen.header_host), vec![]);
        assert_eq!(cut_off(&screen, screen.tabs_host), vec![]);
    }
}

#[test]
fn compact_panes_keep_drafts_and_restore_the_wide_layout() {
    let mut screen = Verify::demo_criteria();
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, (1440.0, 900.0), &mut text);
    let statement = row(&screen, "AC-1").statement;
    screen.tree.update::<TextArea, _>(statement, |field, cx| {
        field.set_text(cx, "画面幅を変えても残る基準")
    });
    screen.tree.set_focus(Some(statement));
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(screen.tree.focused(), Some(statement));
    assert!(!screen.tree.is_hidden(screen.navigation));
    for pane in 0..3 {
        choose_with_text(&mut screen, &Action::CompactPane(pane), &mut text);
        lay_out_with_text(&mut screen, SMALLEST, &mut text);
        for (index, root) in screen.pane_roots.iter().enumerate() {
            assert_eq!(screen.tree.is_hidden(*root), index != pane);
        }
        assert_eq!(
            row(&screen, "AC-1").statement,
            statement,
            "pane changes must not rebuild the editor"
        );
        assert_eq!(
            screen.tree.get::<TextArea>(statement).unwrap().text(),
            "画面幅を変えても残る基準"
        );
    }
    lay_out_with_text(&mut screen, (1440.0, 900.0), &mut text);
    assert!(screen.tree.is_hidden(screen.navigation));
    assert!(
        screen
            .pane_roots
            .iter()
            .all(|id| !screen.tree.is_hidden(*id))
    );
    assert!(
        screen
            .tree
            .focused()
            .is_some_and(|id| !screen.tree.is_hidden(id))
    );
    let sizes = screen.tree.get::<SplitView>(screen.split).unwrap().sizes();
    assert_eq!(sizes[0], Some(LEFT_WIDTH));
    assert_eq!(sizes[2], Some(RIGHT_WIDTH));
}

#[test]
fn narrow_references_show_the_destination_and_return_to_the_origin_pane() {
    let mut screen = Verify::demo();
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    screen.handle_action(Action::InspectCriterion("AC-1".into()), &mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(screen.compact_pane, 2);
    assert!(!screen.tree.is_hidden(screen.right_host));
    let action = screen
        .actions
        .iter()
        .find_map(|(_, action)| matches!(action, Action::ShowEvidence(_)).then(|| action.clone()))
        .expect("criterion ruling has cited evidence");
    press_button_with_text(&mut screen, &action, &mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(screen.compact_pane, 1);
    assert!(!screen.tree.is_hidden(screen.center_host));
    assert_eq!(
        screen.tree.focused(),
        widget_for(&screen, &Action::LeaveEvidenceFocus)
    );
    press_button_with_text(&mut screen, &Action::LeaveEvidenceFocus, &mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(screen.compact_pane, 2);
    assert!(!screen.tree.is_hidden(screen.right_host));
    assert_eq!(screen.tree.focused(), widget_for(&screen, &action));
}

#[test]
fn collapsed_start_settings_keep_their_values_and_the_auto_assignment_available() {
    let mut screen = Verify::demo_start();
    let initial = start::read(&screen.tree, &screen.start);
    assert!(screen.tree.is_hidden(screen.start.judge));
    assert!(!screen.tree.is_hidden(screen.start.auto_host));
    press_button(&mut screen, &Action::ToggleStartSettings);
    assert!(!screen.tree.is_hidden(screen.start.judge));
    let mut changed = initial;
    changed.max_rounds = 4;
    changed.judge.setup.model = Some("custom-model".into());
    start::fill(
        &mut screen.tree,
        &mut screen.start,
        &changed,
        &mut TextStore::new(Default::default()),
    );
    press_button(&mut screen, &Action::ToggleStartSettings);
    lay_out(&mut screen, SMALLEST);
    let read = start::read(&screen.tree, &screen.start);
    assert_eq!(read.max_rounds, 4);
    assert_eq!(read.judge.setup.model.as_deref(), Some("custom-model"));
    assert!(screen.tree.is_hidden(screen.start.judge));
    let shown = start_text(&screen);
    assert!(shown.contains("最大 4ラウンド"), "{shown}");
    assert!(shown.contains("受け入れ基準を作成"), "{shown}");
    assert_eq!(cut_off(&screen, screen.start.root), vec![]);
    press_button(&mut screen, &Action::ToggleStartSettings);
    assert!(!screen.tree.is_hidden(screen.start.judge));
    assert_eq!(
        start::read(&screen.tree, &screen.start).judge,
        changed.judge
    );
}

#[test]
fn a_result_cell_opens_its_exact_evidence_and_returns_to_the_same_filters_and_focus() {
    let (mut screen, link) = live_with(crate::demo::held());
    type_draft(&mut screen, "追試では画面も確認してください");
    screen.evidence_filters.kind = Some(evidence::Kind::Image);
    let filters = screen.evidence_filters.clone();
    act(
        &mut screen,
        Action::FilterCriteria(matrix::Filter::Differed),
    );
    let action = Action::ShowResultEvidence(PartId::new("claude-2"), "AC-1".into());
    let keys = screen
        .session
        .as_ref()
        .unwrap()
        .latest_result(&PartId::new("claude-2"), "AC-1")
        .unwrap()
        .evidence
        .clone();
    press_button(&mut screen, &action);
    assert_eq!(screen.tab, CenterTab::Evidence);
    assert_eq!(screen.evidence_focus.as_ref().unwrap().keys, keys);
    assert_eq!(screen.evidence_filters, filters);
    assert_eq!(
        screen.tree.focused(),
        widget_for(&screen, &Action::LeaveEvidenceFocus)
    );
    assert_eq!(draft(&screen), "追試では画面も確認してください");
    let mut next = crate::demo::held();
    next.rev += 1;
    link.snapshots.send(snapshot(next, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert_eq!(screen.evidence_focus.as_ref().unwrap().keys, keys);
    press_button(&mut screen, &Action::LeaveEvidenceFocus);
    assert_eq!(screen.tab, CenterTab::Criteria);
    assert_eq!(screen.criteria_filter, matrix::Filter::Differed);
    assert_eq!(screen.evidence_filters, filters);
    assert_eq!(screen.tree.focused(), widget_for(&screen, &action));
    assert_eq!(draft(&screen), "追試では画面も確認してください");
}

#[test]
fn latest_ruling_precedes_results_and_its_evidence_is_actionable() {
    let mut screen = Verify::demo();
    act(&mut screen, Action::SelectCriterion(Some("AC-1".into())));
    let text = all_text(&screen);
    assert!(text.find("最新の判定").unwrap() < text.find("検証者の結果").unwrap());
    let latest = screen.session.as_ref().unwrap().ruling("AC-1").unwrap();
    let key = latest
        .evidence
        .iter()
        .find(|key| {
            screen
                .session
                .as_ref()
                .unwrap()
                .evidence_item(key)
                .is_some_and(|item| item.media().is_none())
        })
        .unwrap()
        .clone();
    assert!(acts(&screen).contains(&Action::ShowEvidence(key)));
    let toggle = Action::ToggleHistory("rulings-AC-1".into());
    press_button(&mut screen, &toggle);
    assert!(screen.expanded_history.contains("rulings-AC-1"));
    assert_eq!(screen.tree.focused(), widget_for(&screen, &toggle));
    act(&mut screen, Action::ShowTab(CenterTab::Report));
    assert!(screen.expanded_history.contains("rulings-AC-1"));
}

#[test]
fn verdict_and_report_references_keep_filters_when_inspecting_their_targets() {
    let mut screen = Verify::demo();
    assert!(acts(&screen).contains(&Action::InspectCriterion("AC-1".into())));
    act(&mut screen, Action::FilterCriteria(matrix::Filter::Blocked));
    press_button(&mut screen, &Action::InspectCriterion("AC-1".into()));
    assert_eq!(screen.criteria_filter, matrix::Filter::Blocked);
    assert_eq!(
        screen.shown_selection(),
        Some(&Selected::Criterion("AC-1".into()))
    );
    act(&mut screen, Action::ShowTab(CenterTab::Report));
    assert!(acts(&screen).contains(&Action::InspectDefect("D1".into())));
    let key = EvidenceKey::new("claude/r1/e1");
    assert!(acts(&screen).contains(&Action::ShowEvidence(key.clone())));
    press_button(&mut screen, &Action::ShowEvidence(key.clone()));
    assert_eq!(screen.evidence_focus.as_ref().unwrap().keys, vec![key]);
    press_button(&mut screen, &Action::LeaveEvidenceFocus);
    assert_eq!(screen.tab, CenterTab::Report);
    assert_eq!(screen.criteria_filter, matrix::Filter::Blocked);
}

#[test]
fn collapsed_progress_keeps_failures_rejections_and_resume_visible() {
    let mut session = crate::demo::held();
    let round = session.rounds.last_mut().unwrap();
    round.briefs[0].receipt.failed = Some("worker disconnected".into());
    round.briefs[1].receipt.replied = None;
    round.briefs[1].receipt.rejected = Some("missing evidence".into());
    let (mut screen, _) = live_with(session);
    assert!(!screen.progress_expanded);
    let strip = labels_under(&screen.tree, screen.progress_host).join("\n");
    for warning in [
        "worker disconnected",
        "missing evidence",
        "停止中",
        "再実行の警告 3",
    ] {
        assert!(strip.contains(warning), "{warning}: {strip}");
    }
    assert!(acts(&screen).contains(&Action::Continue));
    press_button(&mut screen, &Action::ToggleProgress);
    assert_eq!(
        screen.tree.focused(),
        widget_for(&screen, &Action::ToggleProgress)
    );
    assert!(screen.progress_expanded);
}

#[test]
fn supplemental_actions_are_disclosed_without_hiding_retry_or_primary_actions() {
    let mut screen = Verify::demo_held();
    assert!(acts(&screen).contains(&Action::Continue));
    assert!(!acts(&screen).contains(&Action::CopyReport));
    press_button(&mut screen, &Action::ToggleActions);
    for action in [
        Action::CopyReport,
        Action::SaveReport,
        Action::ExportBundle,
        Action::NewVerification,
    ] {
        assert!(acts(&screen).contains(&action));
    }
    assert_eq!(
        screen.tree.focused(),
        widget_for(&screen, &Action::ToggleActions)
    );
    press_button(&mut screen, &Action::ToggleActions);
    assert!(!acts(&screen).contains(&Action::CopyReport));
    assert!(acts(&screen).contains(&Action::Continue));
}

fn shown_keys(screen: &Verify) -> Vec<String> {
    evidence::shown(screen.session.as_ref().unwrap(), &screen.evidence_filters)
        .into_iter()
        .map(|e| e.key.to_string())
        .collect()
}

#[test]
fn ac23_the_evidence_tab_filters_by_verifier_round_kind_criterion_and_rerun_outcome() {
    let mut screen = Verify::demo().with_view(Some(CenterTab::Evidence), None);
    let all = shown_keys(&screen);
    assert_eq!(all.len(), screen.session.as_ref().unwrap().evidence.len());
    let filter = |screen: &mut Verify, f: evidence::Filter| {
        act(screen, Action::FilterEvidence(f));
        shown_keys(screen)
    };
    // By verifier, and あなた.
    let claude = filter(&mut screen, evidence::Filter::Owner(Some("claude".into())));
    assert!(
        claude.iter().all(|k| k.starts_with("claude/")),
        "{claude:?}"
    );
    assert_eq!(claude.len(), 7);
    let mine = filter(&mut screen, evidence::Filter::Owner(Some("user".into())));
    assert_eq!(mine, ["user/1"]);
    act(
        &mut screen,
        Action::FilterEvidence(evidence::Filter::Owner(None)),
    );
    // By round: the person's screenshot belongs to the round it came in.
    let r2 = filter(&mut screen, evidence::Filter::Round(Some(2)));
    assert_eq!(
        r2,
        [
            "claude/r2/e1",
            "claude/r2/e2",
            "codex/r2/e1",
            "claude-2/r2/e1"
        ]
    );
    act(
        &mut screen,
        Action::FilterEvidence(evidence::Filter::Round(None)),
    );
    // By kind.
    let video = filter(
        &mut screen,
        evidence::Filter::Kind(Some(evidence::Kind::Video)),
    );
    assert_eq!(video, ["claude/r1/v1"]);
    let seen = filter(
        &mut screen,
        evidence::Filter::Kind(Some(evidence::Kind::Observation)),
    );
    assert_eq!(seen, ["codex/r1/o1"]);
    act(
        &mut screen,
        Action::FilterEvidence(evidence::Filter::Kind(None)),
    );
    // By re-run outcome.
    let differed = filter(
        &mut screen,
        evidence::Filter::Rerun(Some(evidence::RerunKind::Differed)),
    );
    assert_eq!(differed, ["claude-2/r1/e1", "claude-2/r2/e1"]);
    let timed_out = filter(
        &mut screen,
        evidence::Filter::Rerun(Some(evidence::RerunKind::TimedOut)),
    );
    assert_eq!(timed_out, ["codex/r1/e3"]);
    // By criterion, on top of a re-run outcome: AC-1's differing re-runs.
    act(
        &mut screen,
        Action::FilterEvidence(evidence::Filter::Rerun(Some(evidence::RerunKind::Differed))),
    );
    let ac1 = filter(
        &mut screen,
        evidence::Filter::Criterion(Some("AC-1".into())),
    );
    assert_eq!(ac1, ["claude-2/r1/e1", "claude-2/r2/e1"]);
    // The chip that is on lets its group go when pressed again.
    assert!(acts(&screen).contains(&Action::FilterEvidence(evidence::Filter::Criterion(None))));
    act(&mut screen, Action::ClearEvidenceFilters);
    assert_eq!(shown_keys(&screen), all);
    // Each chip says how many choosing it would show.
    let labels = labels_under(&screen.tree, screen.center_host);
    for expected in [
        "claude · 7",
        "あなた · 1",
        "R2 · 4",
        "動画 · 1",
        "≠ 終了コード相違 · 2",
        "AC-1 · 7",
    ] {
        assert!(
            labels.iter().any(|l| l == expected),
            "{expected}: {labels:?}"
        );
    }
}

#[test]
fn the_evidence_tab_separates_exit_code_comparison_from_output_and_saved_logs() {
    let mut session = crate::demo::session();
    let item = session
        .evidence
        .iter_mut()
        .find(|e| e.key == key("claude/r1/e2"))
        .unwrap();
    item.rerun = Some(verify::model::types::Rerun::Matched { exit: 0, log: None });
    let (mut screen, _link) = live_with(session);
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    let labels = labels_under(&screen.tree, screen.center_host);
    for expected in [
        "↻ 終了コード一致（0）",
        "出力内容は未比較（ウィジェットは終了コードだけを比較します）",
        "再実行ログ未保存",
        "再実行ログ保存済み",
    ] {
        assert!(
            labels.iter().any(|l| l == expected),
            "{expected}: {labels:?}"
        );
    }
}

#[test]
fn ac23_opening_evidence_opens_the_stored_copy_not_the_worktree_file() {
    let workdir = temp("open");
    let (session, reply) = demo_with_files(&workdir);
    let (mut screen, _link) = live_with_dirs(session.clone(), &reply);
    let opened = record_opens(&mut screen);
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    assert!(acts(&screen).contains(&Action::OpenEvidence(key("claude/r1/v1"))));
    // A video: the system player, on the stored copy.
    act(&mut screen, Action::OpenEvidence(key("claude/r1/v1")));
    let stored = reply.join("evidence/r1/claude/video/new-tab.mov");
    assert_eq!(*opened.borrow(), [Open::File(stored.clone())]);
    let worktree = session.worktrees[&PartId::new("claude")]
        .path
        .join("video/new-tab.mov");
    assert!(!opened.borrow().contains(&Open::File(worktree)));
    act(&mut screen, Action::RevealEvidence(key("claude/r1/v1")));
    assert_eq!(opened.borrow().last(), Some(&Open::Reveal(stored)));
    // A command: its stored log in the window's read-only view.
    let before = opened.borrow().len();
    act(&mut screen, Action::OpenEvidence(key("claude/r1/e1")));
    assert_eq!(opened.borrow().len(), before, "a log is not handed to open");
    assert_eq!(screen.log_open, Some(key("claude/r1/e1")));
    assert!(!screen.tree.is_hidden(screen.log.root));
    assert!(screen.tree.is_hidden(screen.center_host));
    let view = screen.tree.get::<TextView>(screen.log.view).unwrap();
    assert_eq!(view.text(), "stored copy of claude/r1/e1\nexit 101\n");
    // Its search highlights what is typed.
    screen.tree.set_focus(Some(screen.log.search));
    let mut text = TextStore::new(Default::default());
    Screen::dispatch(&mut screen, UiEvent::Text("101".into()), &mut text);
    let view = screen.tree.get::<TextView>(screen.log.view).unwrap();
    assert_eq!(view.found_ranges().len(), 1);
    assert!(acts(&screen).contains(&Action::CloseLog));
    act(&mut screen, Action::CloseLog);
    assert!(screen.tree.is_hidden(screen.log.root));
    assert!(!screen.tree.is_hidden(screen.center_host));
    // An item whose copy is gone opens nothing.
    std::fs::remove_file(reply.join("evidence/r1/claude-2/shots/split.png")).unwrap();
    let before = opened.borrow().len();
    act(&mut screen, Action::OpenEvidence(key("claude-2/r1/s1")));
    assert_eq!(opened.borrow().len(), before);
    assert!(toasts(&screen).iter().any(|t| t.contains("見つかりません")));
    let _ = std::fs::remove_dir_all(workdir);
}

#[test]
fn opening_a_command_log_refuses_content_changed_since_ingest() {
    let workdir = temp("changed-command-log");
    let (session, reply) = demo_with_files(&workdir);
    let log_key = key("claude/r1/e1");
    let stored = session
        .evidence_item(&log_key)
        .unwrap()
        .stored
        .as_ref()
        .unwrap();
    let path = reply.join(&stored.path);
    let mut changed = std::fs::read(&path).unwrap();
    changed[0] ^= 1;
    std::fs::write(&path, changed).unwrap();
    let (mut screen, _link) = live_with_dirs(session, &reply);
    act(&mut screen, Action::OpenEvidence(log_key));
    assert!(screen.log_open.is_none());
    assert!(toasts(&screen).iter().any(|t| t.contains("一致しません")));
    let _ = std::fs::remove_dir_all(workdir);
}

/// Whether any widget under `root` draws a picture.
fn draws_a_picture(tree: &UiTree, root: WidgetId) -> bool {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get::<Image>(id).is_some() {
            return true;
        }
        stack.extend(tree.children(id).iter().copied());
    }
    false
}

#[test]
fn ac32_invalid_media_keep_labeled_fallbacks_without_writing_sidecars() {
    let workdir = temp("cards");
    let (session, reply) = demo_with_files(&workdir);
    // This fixture stores plain text in the media files. Invalid image data
    // keeps its metadata and external-open action while previewing fails.
    let before = files_with_times(&workdir);
    let (mut screen, _link) = live_with_dirs(session, &reply);
    let opened = record_opens(&mut screen);
    // The thread's strip: kind, format, size, caption, who, round, ▶ and
    // the video's marks.
    act(&mut screen, Action::SelectCriterion(Some("AC-1".into())));
    let thread = all_text(&screen);
    for expected in [
        "動画 · MOV",
        "▶",
        "cd /tmp、⌘T、新しいタブで pwd",
        "バイト",
        "▶ 00:04 ⌘T を押す",
        "▶ 00:06.5 新しいタブが $HOME を表示",
        "画像 · PNG",
        "あなた",
        "右のペインで cd /tmp のあと ⌘T、新しいタブは $HOME",
    ] {
        assert!(thread.contains(expected), "{expected}: {thread}");
    }
    // The size is the stored copy's, in bytes.
    let video = screen
        .session
        .as_ref()
        .unwrap()
        .evidence_item(&key("claude/r1/v1"))
        .unwrap()
        .stored
        .clone()
        .unwrap();
    assert!(thread.contains(&evidence::bytes(video.bytes)), "{thread}");
    // The gallery: the same cards, grouped by criterion, drawn (laid out
    // and painted as a snapshot is).
    act(&mut screen, Action::ShowTab(CenterTab::Gallery));
    lay_out(&mut screen, (1440.0, 900.0));
    let gallery = labels_under(&screen.tree, screen.center_host);
    assert!(gallery.iter().any(|l| l == "動画 · MOV"), "{gallery:?}");
    assert!(
        gallery
            .iter()
            .any(|l| l == "AC-2 分割したペインも元のペインの作業ディレクトリを引き継ぐ"),
        "{gallery:?}"
    );
    assert!(
        !gallery.iter().any(|l| l.starts_with("$ cargo")),
        "the gallery shows media only"
    );
    // No picture anywhere, and nothing written beside the stored copies.
    let root = screen.tree.children(screen.board)[0];
    assert!(!draws_a_picture(&screen.tree, root));
    assert_eq!(files_with_times(&workdir), before);
    // 開く on a card asks for the stored copy.
    act(&mut screen, Action::OpenEvidence(key("user/1")));
    assert_eq!(
        *opened.borrow(),
        [Open::File(reply.join("evidence/user/1.png"))]
    );
    let _ = std::fs::remove_dir_all(workdir);
}

#[test]
fn a_criterions_thread_leaves_out_media_whose_shows_names_another_criterion() {
    let mut session = crate::demo::session();
    let video = key("claude/r1/v1");
    let caption = "cd /tmp、⌘T、新しいタブで pwd";
    // The video shows AC-1 only; claude's AC-2 result cites it too.
    let item = session
        .evidence
        .iter_mut()
        .find(|e| e.key == video)
        .unwrap();
    let EvidenceBody::File { shows, .. } = &mut item.body else {
        panic!("{:?}", item.body);
    };
    *shows = vec!["AC-1".into()];
    session
        .results
        .iter_mut()
        .find(|r| r.part == PartId::new("claude") && r.criterion == "AC-2")
        .unwrap()
        .evidence
        .push(video.clone());
    let item = session.evidence_item(&video).unwrap();
    assert!(!evidence::relates(&session, item, "AC-2"));
    let (mut screen, _link) = live_with(session);
    act(&mut screen, Action::SelectCriterion(Some("AC-2".into())));
    let thread = all_text(&screen);
    assert!(thread.contains("基準 AC-2"), "{thread}");
    assert!(!thread.contains(caption), "{thread}");
    act(&mut screen, Action::SelectCriterion(Some("AC-1".into())));
    assert!(all_text(&screen).contains(caption));
}

#[test]
fn the_defects_board_filters_and_a_row_opens_its_thread_with_repro_steps() {
    let mut screen = Verify::demo().with_view(Some(CenterTab::Defects), None);
    let rows = |screen: &Verify| {
        acts(screen)
            .into_iter()
            .filter(|a| matches!(a, Action::SelectDefect(Some(_))))
            .count()
    };
    assert_eq!(rows(&screen), 2);
    act(&mut screen, Action::ToggleSeverity(Severity::High));
    assert_eq!(rows(&screen), 1);
    act(&mut screen, Action::ToggleSeverity(Severity::High));
    act(&mut screen, Action::ToggleCategory("falsify".into()));
    assert_eq!(rows(&screen), 1);
    act(&mut screen, Action::ClearDefectFilters);
    act(
        &mut screen,
        Action::FilterReporter(Some(PartId::new("claude"))),
    );
    assert_eq!(rows(&screen), 2, "claude raised D1 and cross-checked D2");
    act(
        &mut screen,
        Action::FilterReporter(Some(PartId::new("claude-2"))),
    );
    assert_eq!(rows(&screen), 0);
    act(&mut screen, Action::ClearDefectFilters);
    act(&mut screen, Action::SelectDefect(Some("D2".into())));
    let thread = all_text(&screen);
    assert!(thread.contains("不具合 D2"), "{thread}");
    assert!(thread.contains("再現手順"), "{thread}");
    assert!(thread.contains("⇄ 再現"), "{thread}");
    let board = labels_under(&screen.tree, screen.center_host).join("\n");
    assert!(
        board.contains("再現手順: 1. cd /tmp のペインを閉じる"),
        "{board}"
    );
}

#[test]
fn the_report_tab_is_provisional_until_a_verdict() {
    let held = Verify::demo_held();
    let tabs = labels_under(&held.tree, held.tabs_host);
    assert!(tabs.contains(&"レポート（暫定）".to_owned()), "{tabs:?}");
    let done = Verify::demo().with_view(Some(CenterTab::Report), None);
    let tabs = labels_under(&done.tree, done.tabs_host);
    assert!(tabs.contains(&"レポート".to_owned()), "{tabs:?}");
    let report = labels_under(&done.tree, done.center_host).join("\n");
    assert!(report.contains("総合判定"), "{report}");
}

#[test]
fn the_progress_strip_names_the_round_steps_and_re_runs() {
    let mut held = Verify::demo_held();
    act(&mut held, Action::ToggleProgress);
    let strip = labels_under(&held.tree, held.progress_host);
    for expected in [
        "ラウンド 1 / 2 · 独立検証",
        "✓ 基準策定",
        "✓ 判定",
        "再実行 9/9",
        "停止中",
        "再実行相違 1",
    ] {
        assert!(strip.iter().any(|l| l == expected), "{expected}: {strip:?}");
    }
    assert!(!strip.iter().any(|l| l == "完了"), "{strip:?}");
    let mut confirming = Verify::demo_criteria();
    act(&mut confirming, Action::ToggleProgress);
    let strip = labels_under(&confirming.tree, confirming.progress_host);
    assert!(strip.iter().any(|l| l == "基準確認待ち"), "{strip:?}");
    assert!(
        strip.iter().any(|l| l == "● 基準策定（確認待ち）"),
        "{strip:?}"
    );
}

#[test]
fn a_verifier_card_shows_its_strategy_results_and_worktree() {
    let screen = Verify::demo_held();
    let cards = labels_under(&screen.tree, screen.left_host);
    for expected in ["仕様適合", "反証", "回帰", "R1 の結果 ✓ 3 ✗ 1 ⊘ 0 – 1"] {
        assert!(cards.iter().any(|l| l == expected), "{expected}: {cards:?}");
    }
    assert!(acts(&screen).contains(&Action::OpenWorktree(PartId::new("claude"))));
    // The finished demo removed its worktrees: nothing to open.
    let done = Verify::demo();
    assert!(
        !acts(&done)
            .iter()
            .any(|a| matches!(a, Action::OpenWorktree(_)))
    );
}

#[test]
fn ac27_worktree_and_snapshot_buttons_open_finder_through_the_opener() {
    let workdir = temp("worktree");
    let mut session = crate::demo::held();
    let tree_dir = workdir.join("verify-ver-demo-claude");
    std::fs::create_dir_all(&tree_dir).unwrap();
    session.workdir = workdir.clone();
    session
        .worktrees
        .get_mut(&PartId::new("claude"))
        .unwrap()
        .path = tree_dir.clone();
    let reply = store::reply_dir(&session);
    std::fs::create_dir_all(store::target_dir(&reply)).unwrap();
    let (mut screen, link) = live_with_dirs(session, &reply);
    let opened = record_opens(&mut screen);
    act(&mut screen, Action::OpenWorktree(PartId::new("claude")));
    act(&mut screen, Action::OpenSnapshot);
    assert_eq!(
        *opened.borrow(),
        [Open::File(tree_dir), Open::File(store::target_dir(&reply))]
    );
    act(&mut screen, Action::FocusPane(PartId::new("codex")));
    assert_eq!(
        commands(&link),
        [Command::Focus {
            part: PartId::new("codex")
        }]
    );
    let _ = std::fs::remove_dir_all(workdir);
}

// ---- round controls and the composer ----

/// L1-4 item 2, L1-7 item 2: the progress strip counts every item asked
/// for re-run, those of a verifier whose script could not be written
/// (`not_run`, no `RerunRequested`) too, as the round's evidence lists them.
#[test]
fn the_rerun_count_holds_the_items_whose_script_could_not_be_written() {
    use verify::model::types::{EvidenceBody, Isolation, Rerun};
    let mut session = crate::demo::held();
    assert_eq!(session.isolation, Isolation::Worktree);
    let asked: Vec<(PartId, EvidenceKey)> = session
        .evidence
        .iter()
        .filter(|e| matches!(e.body, EvidenceBody::Command { rerun: true, .. }))
        .filter_map(|e| {
            e.key
                .split()
                .filter(|(_, r, _)| *r == 1)
                .map(|(p, ..)| (p, e.key.clone()))
        })
        .collect();
    let parts: std::collections::BTreeSet<&PartId> = asked.iter().map(|(p, _)| p).collect();
    assert!(parts.len() >= 2, "{asked:?}");
    // One verifier's script was never written: its items end `not_run`.
    let unwritten = (*parts.iter().next().unwrap()).clone();
    session.rounds[0].reruns.remove(&unwritten);
    for e in &mut session.evidence {
        if asked.iter().any(|(p, k)| *p == unwritten && *k == e.key) {
            e.rerun = Some(Rerun::NotRun {
                why: "再実行スクリプトを書けません".into(),
                log: None,
            });
        }
    }
    let round = session.rounds[0].clone();
    assert_eq!(
        progress::reruns(&session, &round),
        (asked.len(), asked.len())
    );
    // Not yet ended: counted as asked, not done.
    for e in &mut session.evidence {
        if asked.iter().any(|(p, k)| *p == unwritten && *k == e.key) {
            e.rerun = None;
        }
    }
    let unwritten_items = asked.iter().filter(|(p, _)| *p == unwritten).count();
    assert_eq!(
        progress::reruns(&session, &round),
        (asked.len() - unwritten_items, asked.len())
    );
}

/// L1-4 item 6, L1-7: an ended verification whose worktree is still
/// there (its removal failed: locked, say) offers no +1 / +3, which the
/// engine would refuse until it is removed; once removed, it does.
#[test]
fn extending_is_not_offered_while_an_ended_verifications_worktree_is_left() {
    let mut session = crate::demo::session();
    assert!(session.closed && session.extendable().is_ok());
    session
        .worktrees
        .get_mut(&PartId::new("codex"))
        .unwrap()
        .state = verify::model::types::WorktreeState::Made;
    let (mut screen, _link) = live_with(session);
    press_button(&mut screen, &Action::ToggleActions);
    let a = acts(&screen);
    assert!(a.contains(&Action::CopyReport), "{a:?}");
    assert!(
        !a.contains(&Action::Extend(1)) && !a.contains(&Action::Extend(3)),
        "{a:?}"
    );
    let (mut screen, _link) = live_with(crate::demo::session());
    press_button(&mut screen, &Action::ToggleActions);
    let a = acts(&screen);
    assert!(
        a.contains(&Action::Extend(1)) && a.contains(&Action::Extend(3)),
        "{a:?}"
    );
}

#[test]
fn round_controls_and_pane_jumps_reach_the_runner() {
    let (mut screen, link) = live_with(crate::demo::held());
    let a = acts(&screen);
    for part in ["claude", "codex", "claude-2", "judge"] {
        assert!(a.contains(&Action::FocusPane(PartId::new(part))), "{part}");
    }
    assert!(widget_for(&screen, &Action::Continue).is_some());
    act(&mut screen, Action::Continue);
    act(&mut screen, Action::SetHold(false));
    act(&mut screen, Action::Extend(3));
    act(&mut screen, Action::Retry);
    assert_eq!(
        commands(&link),
        [
            Command::Continue,
            Command::SetHold { hold: false },
            Command::Extend { by: 3 },
            Command::Retry,
        ]
    );
    assert!(!screen.tree.is_hidden(screen.composer.root));
}

#[test]
fn retry_is_offered_exactly_when_the_engine_has_something_to_retry() {
    use verify::model::types::{Phase, Worktree, WorktreeState};
    let offers = |session: Session| {
        let (screen, _link) = live_with(session);
        acts(&screen).contains(&Action::Retry)
    };
    let gave_up = Some("reply rejected 2 times".to_owned());
    // The judge's criteria, turned down up to the limit before round 1.
    let mut s = crate::demo::criteria_held();
    s.criteria_accepted = false;
    s.criteria_brief.as_mut().unwrap().receipt.failed = gave_up.clone();
    assert!(offers(s), "the criteria brief");
    // Round 1's worktrees could not be made (a full disk).
    let mut s = crate::demo::criteria_held();
    s.frozen_at = Some(1);
    s.worktrees.insert(
        PartId::new("claude"),
        Worktree {
            path: PathBuf::from("/w-wt/verify-ver-demo-criteria-claude"),
            state: WorktreeState::Failed {
                reason: "No space left on device".into(),
            },
        },
    );
    assert!(offers(s), "the worktrees");
    // A verifier that gave up while the round is verified...
    let mut s = crate::demo::held();
    let round = s.rounds.last_mut().unwrap();
    round.phase = Phase::Verifying;
    round.briefs[0].receipt.replied = None;
    round.briefs[0].receipt.failed = gave_up.clone();
    assert!(offers(s.clone()), "a verifier's work brief");
    // ...is not taken up once the round is ruled: only the judge's is.
    let round = s.rounds.last_mut().unwrap();
    round.phase = Phase::Ruling;
    let judge = round.judge_brief.as_mut().unwrap();
    judge.receipt.replied = None;
    assert!(!offers(s.clone()), "nothing the engine retries");
    s.rounds
        .last_mut()
        .unwrap()
        .judge_brief
        .as_mut()
        .unwrap()
        .receipt
        .failed = gave_up;
    assert!(offers(s), "the ruling brief");
}

#[test]
fn return_on_a_held_verification_goes_to_the_next_round() {
    let (mut screen, link) = live_with(crate::demo::held());
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert_eq!(commands(&link), vec![Command::Continue]);
}

fn type_draft(screen: &mut Verify, body: &str) {
    screen
        .tree
        .update::<TextArea, _>(screen.composer.area, |a, cx| a.set_text(cx, body));
}

fn draft(screen: &Verify) -> String {
    composer::text(&screen.tree, &screen.composer)
}

#[test]
fn return_on_a_running_verification_sends_the_draft() {
    let mut running = crate::demo::held();
    running.hold = false;
    let (mut screen, link) = live_with(running);
    type_draft(&mut screen, "AC-2 は Linux でも");
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert!(matches!(
        commands(&link).as_slice(),
        [Command::Intervene { body, to }] if body == "AC-2 は Linux でも" && to.is_empty()
    ));
}

#[test]
fn the_composer_addresses_everyone_each_verifier_or_the_judge() {
    let session = crate::demo::held();
    let labels: Vec<String> = composer::choices(&session)
        .into_iter()
        .map(|(l, _)| l)
        .collect();
    assert_eq!(labels, ["全員", "claude", "codex", "claude-2", "判定役"]);
    let (mut screen, link) = live_with(session);
    let mut text = TextStore::new(Default::default());
    // The menu's last entry: the judge.
    for _ in 0..4 {
        let recipients = screen.composer.recipients;
        press_down(&mut screen, recipients, &mut text);
    }
    type_draft(&mut screen, "AC-5 は保留で");
    act(&mut screen, Action::Send);
    assert_eq!(
        commands(&link),
        [Command::Intervene {
            to: vec![PartId::new("judge")],
            body: "AC-5 は保留で".into()
        }]
    );
}

fn with_intervention(mut session: Session, body: &str) -> Session {
    let n = session.messages.len() + 1;
    session.messages.push(verify::model::types::Message {
        id: verify::model::types::MessageId::nth(n),
        round: 1,
        author: verify::model::types::Author::User,
        kind: verify::model::types::MsgKind::Intervention,
        to: Vec::new(),
        body: body.to_owned(),
        at: 1,
    });
    session
}

#[test]
fn a_sent_draft_clears_when_it_reaches_the_log_unless_rewritten() {
    for (rewrite, left) in [(None, ""), (Some("別の下書き"), "別の下書き")] {
        let (mut screen, link) = live_with(crate::demo::held());
        type_draft(&mut screen, "AC-2 も見て");
        act(&mut screen, Action::Send);
        if let Some(text) = rewrite {
            type_draft(&mut screen, text);
        }
        assert_eq!(commands(&link).len(), 1);
        let mut next = with_intervention(crate::demo::held(), "AC-2 も見て");
        next.rev += 1;
        link.snapshots.send(snapshot(next, None, 0)).unwrap();
        screen.poll_live(&mut TextStore::new(Default::default()));
        assert_eq!(draft(&screen), left);
        assert_eq!(screen.pending_intervention, None);
    }
}

#[test]
fn a_judge_summary_with_the_sent_text_does_not_count_as_the_send() {
    let (mut screen, link) = live_with(crate::demo::held());
    type_draft(&mut screen, "AC-2 も見て");
    act(&mut screen, Action::Send);
    assert_eq!(commands(&link).len(), 1);
    let mut next = crate::demo::held();
    let n = next.messages.len() + 1;
    next.messages.push(verify::model::types::Message {
        id: verify::model::types::MessageId::nth(n),
        round: 1,
        author: verify::model::types::Author::Part(PartId::new("judge")),
        kind: verify::model::types::MsgKind::Summary,
        to: Vec::new(),
        body: "AC-2 も見て".to_owned(),
        at: 2,
    });
    next.rev += 1;
    link.snapshots.send(snapshot(next, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert_eq!(draft(&screen), "AC-2 も見て");
    assert!(screen.pending_intervention.is_some());
}

#[test]
fn ending_a_verification_asks_first_and_return_keeps_it_running() {
    let (mut screen, link) = live_with(crate::demo::held());
    act(&mut screen, Action::Close);
    assert!(screen.close_alert.is_some());
    assert_eq!(commands(&link), vec![]);
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert!(screen.close_alert.is_none());
    assert_eq!(commands(&link), vec![]);
    act(&mut screen, Action::Close);
    press(&mut screen, noa_gpui_core::Key::Escape);
    assert_eq!(commands(&link), vec![]);
    act(&mut screen, Action::Close);
    press(&mut screen, noa_gpui_core::Key::Tab);
    press(&mut screen, noa_gpui_core::Key::Space);
    assert!(screen.close_alert.is_none());
    assert_eq!(commands(&link), vec![Command::Close]);
}

/// The alert `id` opened with its cancelling button focused, and which
/// button that is.
fn asks_with_cancel_focused(screen: &Verify, id: Option<WidgetId>) -> Vec<String> {
    let id = id.expect("a confirmation shows");
    assert_eq!(screen.tree.focused(), Some(id));
    let alert = screen.tree.get::<Alert>(id).unwrap();
    assert_eq!(alert.focused_control(), 0);
    assert_eq!(alert.buttons()[0], "キャンセル");
    alert.buttons().to_vec()
}

#[test]
fn return_sends_nothing_at_all_while_a_confirmation_shows() {
    // Held before its next round, with a draft: Return alone is
    // 次のラウンドへ, so the window does have a Return default.
    let held = crate::demo::held();
    assert!(held.waits_to_continue());
    let (mut probe, probe_link) = live_with(held.clone());
    press(&mut probe, noa_gpui_core::Key::Enter);
    assert_eq!(commands(&probe_link), [Command::Continue]);

    let (mut screen, link) = live_with(held);
    type_draft(&mut screen, "AC-2 も見て");
    act(&mut screen, Action::Close);
    let buttons = asks_with_cancel_focused(&screen, screen.close_alert);
    assert_eq!(buttons, ["キャンセル", "検証を終了"]);
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert_eq!(commands(&link), []);
    assert!(screen.close_alert.is_none());
    assert_eq!(draft(&screen), "AC-2 も見て");

    // Finished: ペインをすべて閉じる… asks, and Return sends nothing.
    let (mut screen, link) = live_with(crate::demo::session());
    type_draft(&mut screen, "AC-2 も見て");
    act(&mut screen, Action::ClosePanes);
    let buttons = asks_with_cancel_focused(&screen, screen.panes_alert);
    assert_eq!(buttons, ["キャンセル", "ペインを閉じる"]);
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert_eq!(commands(&link), []);
    assert!(screen.panes_alert.is_none());

    // A stored interrupted one: ワークツリーを削除… asks the same way.
    let root = temp("worktrees-return");
    let dir = stored_unfinished(&root);
    let (channel, link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    let _ = commands(&link);
    act(&mut screen, Action::RemoveWorktrees);
    let buttons = asks_with_cancel_focused(&screen, screen.worktrees_alert);
    assert_eq!(buttons, ["キャンセル", "ワークツリーを削除"]);
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert_eq!(commands(&link), []);
    assert!(screen.worktrees_alert.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn closing_the_panes_is_a_critical_confirmation_that_says_the_agents_end() {
    let (mut screen, _link) = live_with(crate::demo::session());
    let button = widget_for(&screen, &Action::ClosePanes).unwrap();
    assert_eq!(
        screen.tree.get::<Button>(button).unwrap().label(),
        "ペインをすべて閉じる…"
    );
    act(&mut screen, Action::ClosePanes);
    let alert = screen
        .tree
        .get::<Alert>(screen.panes_alert.unwrap())
        .unwrap();
    // The toolkit reads neither back but in its debug form.
    let shown = format!("{alert:?}");
    assert!(shown.contains("style: Critical"), "{shown}");
    assert!(shown.contains("エージェントは終了します"), "{shown}");
    assert!(shown.contains("元に戻せず"), "{shown}");
}

#[test]
fn an_ending_verification_takes_its_end_confirmation_away() {
    let (mut screen, link) = live_with(crate::demo::held());
    act(&mut screen, Action::Close);
    assert!(screen.close_alert.is_some());
    // The runner ends it on its own (its last round ruled) meanwhile.
    let mut ended = crate::demo::held();
    ended.closed = true;
    ended.rev += 1;
    link.snapshots.send(snapshot(ended, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(screen.close_alert.is_none());
    assert!(
        screen
            .tree
            .overlays()
            .next()
            .is_none_or(|top| { screen.tree.get::<Alert>(top).is_none() })
    );
    assert_eq!(commands(&link), []);
}

/// The first scroll view under `host`.
fn scroll_under(screen: &Verify, host: WidgetId) -> WidgetId {
    let mut stack = vec![host];
    while let Some(id) = stack.pop() {
        if screen.tree.get::<ScrollView>(id).is_some() {
            return id;
        }
        stack.extend(screen.tree.children(id).iter().rev());
    }
    panic!("no scroll view")
}

#[test]
fn a_new_system_appearance_draws_fixed_colours_again_and_keeps_what_the_person_did() {
    let mut text = TextStore::new(Default::default());
    let (mut screen, _link) = live_with(crate::demo::session());
    act(&mut screen, Action::SelectCriterion(Some("AC-1".into())));
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    let list = scroll_under(&screen, screen.center_host);
    screen
        .tree
        .update::<ScrollView, _>(list, |s, cx| s.set_offset(cx, 80.0));
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    assert_eq!(screen.tree.get::<ScrollView>(list).unwrap().offset(), 80.0);
    let close = widget_for(&screen, &Action::ClosePanes).unwrap();
    screen.tree.set_focus(Some(close));
    let ink = |screen: &Verify, id: WidgetId| screen.tree.computed_style(id).unwrap().color;
    let critical = |screen: &Verify| {
        Some(crate::chrome::look::tone_ink(screen.tree.theme(), Tone::Critical).into())
    };
    assert_eq!(ink(&screen, close), critical(&screen));
    let before = screen.tree.theme().appearance;
    let other = match before {
        noa_gpui_core::Appearance::Dark => noa_gpui_core::Appearance::Light,
        _ => noa_gpui_core::Appearance::Dark,
    };
    Screen::set_system_appearance(&mut screen, other);
    assert_eq!(screen.tree.theme().appearance, other);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    // The button is built again in the new appearance's ink...
    let now = widget_for(&screen, &Action::ClosePanes).unwrap();
    assert_ne!(now, close);
    assert_eq!(ink(&screen, now), critical(&screen));
    assert_ne!(ink(&screen, now), ink_of(before));
    // ...with the focus, the selection and the scroll where they were.
    assert_eq!(screen.tree.focused(), Some(now));
    assert_eq!(screen.selected, Some(Selected::Criterion("AC-1".into())));
    let list = scroll_under(&screen, screen.center_host);
    assert_eq!(screen.tree.get::<ScrollView>(list).unwrap().offset(), 80.0);

    // A criterion being edited keeps its draft, its field and its caret.
    let (mut screen, _link) = live_with(crate::demo::criteria_held());
    lay_out_with_text(&mut screen, (1280.0, 800.0), &mut text);
    let field = screen.editor.rows[1].how;
    screen.tree.set_focus(Some(field));
    screen.tree.update::<TextArea, _>(field, |a, cx| {
        a.set_text(cx, "cargo test -p noa-app");
        a.select(cx, 5..5);
    });
    Screen::set_system_appearance(&mut screen, other);
    lay_out_with_text(&mut screen, (1280.0, 800.0), &mut text);
    let now = screen.editor.rows[1].how;
    assert_ne!(now, field);
    assert_eq!(screen.tree.focused(), Some(now));
    let area = screen.tree.get::<TextArea>(now).unwrap();
    assert_eq!(area.text(), "cargo test -p noa-app");
    assert_eq!(area.selection(), 5..5);
}

/// The critical ink a destructive button has at rest in `appearance`.
fn ink_of(appearance: noa_gpui_core::Appearance) -> Option<noa_gpui_core::Paint> {
    let theme = noa_gpui_core::Theme::dark().with_appearance(appearance);
    Some(crate::chrome::look::tone_ink(&theme, Tone::Critical).into())
}

#[test]
fn a_rebuild_while_the_person_types_a_criterion_keeps_the_field_and_its_caret() {
    let mut text = TextStore::new(Default::default());
    let (mut screen, _link) = live_with(crate::demo::criteria_held());
    lay_out_with_text(&mut screen, (720.0, 1000.0), &mut text);
    assert!(!screen.pane_short);
    let field = screen.editor.rows[0].statement;
    screen.tree.set_focus(Some(field));
    screen.tree.update::<TextArea, _>(field, |a, cx| {
        a.set_text(cx, "新しいタブは作業ディレクトリを継ぐ");
        a.select(cx, 6..12);
    });
    // The window gets shorter under the typing: the pane folds its
    // composer and is built again.
    lay_out_with_text(&mut screen, (720.0, 420.0), &mut text);
    assert!(screen.pane_short);
    let now = screen.editor.rows[0].statement;
    assert_ne!(now, field);
    assert_eq!(screen.tree.focused(), Some(now));
    let area = screen.tree.get::<TextArea>(now).unwrap();
    assert_eq!(area.text(), "新しいタブは作業ディレクトリを継ぐ");
    assert_eq!(area.selection(), 6..12);
}

#[test]
fn the_shown_tab_is_a_selected_segment_and_the_filters_on_are_selected_buttons() {
    let mut screen = Verify::demo().with_view(Some(CenterTab::Defects), None);
    let is_selected = |screen: &Verify, action: &Action| {
        let id = widget_for(screen, action).unwrap();
        screen.tree.get::<Button>(id).unwrap().is_selected()
    };
    assert!(segment_on(&screen, &Action::ShowTab(CenterTab::Defects)));
    assert!(!segment_on(&screen, &Action::ShowTab(CenterTab::Criteria)));
    assert!(is_selected(
        &screen,
        &Action::ToggleStatus(DefectStatus::Agreed)
    ));
    act(&mut screen, Action::ToggleSeverity(Severity::Critical));
    assert!(is_selected(
        &screen,
        &Action::ToggleSeverity(Severity::Critical)
    ));
    // The gallery is the evidence tab's other face: its tab stays on.
    act(&mut screen, Action::ShowTab(CenterTab::Gallery));
    let gallery = Action::ShowTab(CenterTab::Gallery);
    assert!(segment_on(&screen, &gallery));
    let views = screen
        .actions
        .iter()
        .filter(|(id, a)| *a == gallery && screen.focus_scope(*id) == screen.center_host)
        .map(|(id, _)| *id)
        .next()
        .expect("the 一覧/ギャラリー switch");
    assert_eq!(segment_shown(&screen, views), 1);
}

/// Presses the focused widget with Space and returns the action the
/// widget focused afterwards carries.
fn press_focused(screen: &mut Verify, action: &Action) -> Option<Action> {
    let id = widget_for(screen, action).unwrap();
    screen.tree.set_focus(Some(id));
    press(screen, noa_gpui_core::Key::Space);
    let focused = screen.tree.focused()?;
    screen
        .actions
        .iter()
        .find(|(id, _)| *id == focused)
        .map(|(_, a)| a.clone())
}

#[test]
fn keyboard_focus_stays_on_what_was_pressed() {
    let mut screen = Verify::demo();
    let ac2 = Action::SelectCriterion(Some("AC-2".into()));
    let clear = Action::SelectCriterion(None);
    assert_eq!(press_focused(&mut screen, &ac2), Some(clear.clone()));
    assert_eq!(screen.selected, Some(Selected::Criterion("AC-2".into())));
    assert_eq!(press_focused(&mut screen, &clear), Some(ac2));
    assert_eq!(screen.selected, None);
    let evidence = Action::ShowTab(CenterTab::Evidence);
    choose(&mut screen, &evidence);
    assert_eq!(screen.tab, CenterTab::Evidence);
    let focused = screen.tree.focused().expect("focus kept");
    assert_eq!(widget_for(&screen, &evidence), Some(focused));
    assert!(segment_on(&screen, &evidence));
}

#[test]
fn keyboard_focus_survives_a_new_state_of_the_verification() {
    let (mut screen, link) = live_with(crate::demo::held());
    let tab = Action::ShowTab(CenterTab::Defects);
    let id = widget_for(&screen, &tab).unwrap();
    screen.tree.set_focus(Some(id));
    let mut next = crate::demo::held();
    next.rev += 1;
    link.snapshots.send(snapshot(next, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    let focused = screen.tree.focused().expect("focus kept");
    assert_ne!(focused, id, "the screen was rebuilt");
    assert_eq!(widget_for(&screen, &tab), Some(focused));
}

struct RefusingClipboard;

impl noa_gpui_core::clipboard::Clipboard for RefusingClipboard {
    fn read_text(&mut self) -> Option<String> {
        Some("前の内容".to_owned())
    }
    fn write_text(&mut self, _text: &str) {}
}

struct WriteOnlyClipboard;

impl noa_gpui_core::clipboard::Clipboard for WriteOnlyClipboard {
    fn read_text(&mut self) -> Option<String> {
        None
    }
    fn write_text(&mut self, _text: &str) {}
}

#[test]
fn copying_the_report_says_whether_it_reached_the_clipboard() {
    let mut screen = Verify::demo();
    act(&mut screen, Action::CopyReport);
    assert_eq!(
        screen.tree.clipboard().read_text(),
        Some(store::report_text(screen.session.as_ref().unwrap()))
    );
    assert_eq!(
        toasts(&screen),
        ["レポートをクリップボードにコピーしました"]
    );
    let mut screen = Verify::demo();
    screen.tree.set_clipboard(Box::new(RefusingClipboard));
    act(&mut screen, Action::CopyReport);
    assert_eq!(
        toasts(&screen),
        ["レポートをクリップボードにコピーできませんでした"]
    );
    let mut screen = Verify::demo();
    screen.tree.set_clipboard(Box::new(WriteOnlyClipboard));
    act(&mut screen, Action::CopyReport);
    assert_eq!(
        toasts(&screen),
        ["レポートをコピーしましたが、クリップボードを読み返して確かめられませんでした"]
    );
}

#[test]
fn the_report_is_saved_alone_or_exported_with_its_evidence() {
    let workdir = temp("save");
    let (session, reply) = demo_with_files(&workdir);
    let (mut screen, _link) = live_with_dirs(session.clone(), &reply);
    let mut text = TextStore::new(Default::default());
    // レポートのみ.
    act(&mut screen, Action::SaveReport);
    let asked = Screen::take_file_dialogs(&mut screen);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].save);
    assert_eq!(asked[0].file_name, "ver-demo.md");
    let alone = workdir.join("out/ver-demo.md");
    std::fs::create_dir_all(alone.parent().unwrap()).unwrap();
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Saved(alone.clone()),
        &mut text,
    );
    assert_eq!(
        std::fs::read_to_string(&alone).unwrap(),
        store::report_text(&session)
    );
    // 証跡ごと書き出す: a new folder with the report and every copy.
    act(&mut screen, Action::ExportBundle);
    let asked = Screen::take_file_dialogs(&mut screen);
    assert!(asked[0].save);
    let bundle = workdir.join("out/bundle");
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Saved(bundle.clone()),
        &mut text,
    );
    assert_eq!(
        std::fs::read_to_string(bundle.join("report.md")).unwrap(),
        export::report_markdown(&session, None)
    );
    assert!(
        bundle
            .join("evidence/r1/claude/video/new-tab.mov")
            .is_file()
    );
    assert!(bundle.join("evidence/user/1.png").is_file());
    // Never over what is there.
    act(&mut screen, Action::ExportBundle);
    let _ = Screen::take_file_dialogs(&mut screen);
    Screen::file_dialog_finished(&mut screen, FileDialogResult::Saved(bundle), &mut text);
    assert!(
        toasts(&screen)
            .iter()
            .any(|t| t.starts_with("書き出せませんでした")),
        "{:?}",
        toasts(&screen)
    );
    let _ = std::fs::remove_dir_all(workdir);
}

#[test]
fn file_dialog_answers_do_not_write_or_attach_to_a_different_verification() {
    let root = temp("stale-dialogs");
    let (session, reply) = demo_with_files(&root);
    let (mut screen, link) = live_with_dirs(session, &reply);
    let mut text = TextStore::new(Default::default());
    act(&mut screen, Action::SaveReport);
    act(&mut screen, Action::ExportBundle);
    assert_eq!(Screen::take_file_dialogs(&mut screen).len(), 2);
    act(&mut screen, Action::NewVerification);
    let mut next = crate::demo::held();
    next.id = verify::model::types::SessionId::new("ver-next");
    link.snapshots
        .send(snapshot(
            next.clone(),
            Some((reply.clone(), root.clone())),
            1,
        ))
        .unwrap();
    screen.poll_live(&mut text);
    // A new request stays correctly paired even when the old dialogs finish late.
    act(&mut screen, Action::SaveReport);
    assert_eq!(Screen::take_file_dialogs(&mut screen).len(), 1);
    let stale_report = root.join("stale.md");
    let stale_bundle = root.join("stale-bundle");
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Saved(stale_report.clone()),
        &mut text,
    );
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Saved(stale_bundle.clone()),
        &mut text,
    );
    assert!(!stale_report.exists());
    assert!(!stale_bundle.exists());
    let current = root.join("current.md");
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Saved(current.clone()),
        &mut text,
    );
    assert_eq!(
        std::fs::read_to_string(current).unwrap(),
        store::report_text(&next)
    );
    act(&mut screen, Action::AttachEvidence);
    assert_eq!(Screen::take_file_dialogs(&mut screen).len(), 1);
    next.id = verify::model::types::SessionId::new("ver-another");
    link.snapshots
        .send(snapshot(next, Some((reply.clone(), root.clone())), 1))
        .unwrap();
    screen.poll_live(&mut text);
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Opened(vec![reply.join("evidence/user/1.png")]),
        &mut text,
    );
    assert!(screen.attach_current.is_none());
    assert!(screen.attach_queue.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn changing_verifications_dismisses_old_destructive_confirmations() {
    let (mut screen, link) = live_with(crate::demo::held());
    let mut text = TextStore::new(Default::default());
    act(&mut screen, Action::Close);
    assert!(screen.close_alert.is_some());
    let mut next = crate::demo::held();
    next.id = verify::model::types::SessionId::new("ver-next-alert");
    link.snapshots.send(snapshot(next, None, 0)).unwrap();
    screen.poll_live(&mut text);
    assert!(screen.close_alert.is_none());
    assert!(commands(&link).is_empty());
    act(&mut screen, Action::ClosePanes);
    assert!(screen.panes_alert.is_some());
    act(&mut screen, Action::NewVerification);
    assert!(screen.panes_alert.is_none());
    assert_eq!(commands(&link), [Command::Leave]);
}

// ---- requirement A: ペインをすべて閉じる ----

#[test]
fn ac36_the_agents_panes_close_together_only_once_the_verification_has_finished() {
    // Running: not offered.
    let (screen, _link) = live_with(crate::demo::held());
    assert!(!acts(&screen).contains(&Action::ClosePanes));
    // Ended with a verdict, in the window whose runner holds it: offered.
    let finished = crate::demo::session();
    assert!(finished.closed);
    let (mut screen, link) = live_with(finished.clone());
    assert!(acts(&screen).contains(&Action::ClosePanes));
    // It asks first: Return and Escape answer キャンセル.
    act(&mut screen, Action::ClosePanes);
    assert!(screen.panes_alert.is_some());
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert!(screen.panes_alert.is_none());
    act(&mut screen, Action::ClosePanes);
    press(&mut screen, noa_gpui_core::Key::Escape);
    assert_eq!(commands(&link), vec![]);
    // Chosen on purpose, it closes them.
    act(&mut screen, Action::ClosePanes);
    press(&mut screen, noa_gpui_core::Key::Tab);
    press(&mut screen, noa_gpui_core::Key::Space);
    assert_eq!(commands(&link), vec![Command::ClosePanes]);
    // The status bar holds it at the smallest window.
    let (mut fresh, _link) = live_with(finished);
    lay_out(&mut fresh, SMALLEST);
    assert_eq!(cut_off(&fresh, fresh.status_trailing), vec![]);
    // Ended with 終了 (no verdict) counts as finished too.
    let mut ended = crate::demo::held();
    ended.closed = true;
    let (screen, _link) = live_with(ended);
    assert!(acts(&screen).contains(&Action::ClosePanes));
    // A read-only stored window has no Noa to close panes in.
    let root = temp("panes-ro");
    let stored = Verify::stored(&stored_demo(&root)).unwrap();
    assert!(!acts(&stored).contains(&Action::ClosePanes));
    // Nor does the demo.
    assert!(!acts(&Verify::demo()).contains(&Action::ClosePanes));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ac36_an_interrupted_stored_verification_is_not_offered_to_close_its_panes() {
    let root = temp("panes-interrupted");
    let dir = stored_unfinished(&root);
    let (channel, link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    // Where its timeline posts stand is asked; nothing to probe.
    assert_eq!(
        commands(&link),
        [
            Command::Leave,
            Command::StoredTimeline {
                dir: dir.clone(),
                resend: false,
            }
        ],
        "nothing to probe"
    );
    link.panes
        .send(OpenPanes {
            generation: 1,
            dir: dir.clone(),
            count: 4,
        })
        .unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(!acts(&screen).contains(&Action::ClosePanes));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ac36_a_finished_stored_verification_probes_its_panes_and_closes_them_by_folder() {
    let root = temp("panes-stored");
    let dir = stored_demo(&root);
    let (channel, link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    assert_eq!(
        commands(&link),
        [
            Command::Leave,
            Command::ProbePanes { dir: dir.clone() },
            Command::StoredTimeline {
                dir: dir.clone(),
                resend: false,
            }
        ]
    );
    assert!(
        !acts(&screen).contains(&Action::ClosePanes),
        "not yet answered"
    );
    // Another folder's answer, or an older generation's, is not this one.
    for (generation, at, count) in [
        (1, root.join("other"), 3),
        (0, dir.clone(), 3),
        (1, dir.clone(), 0),
    ] {
        link.panes
            .send(OpenPanes {
                generation,
                dir: at,
                count,
            })
            .unwrap();
        screen.poll_live(&mut TextStore::new(Default::default()));
        assert!(!acts(&screen).contains(&Action::ClosePanes));
    }
    link.panes
        .send(OpenPanes {
            generation: 1,
            dir: dir.clone(),
            count: 4,
        })
        .unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(acts(&screen).contains(&Action::ClosePanes));
    act(&mut screen, Action::ClosePanes);
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert_eq!(commands(&link), vec![]);
    act(&mut screen, Action::ClosePanes);
    press(&mut screen, noa_gpui_core::Key::Tab);
    press(&mut screen, noa_gpui_core::Key::Space);
    assert_eq!(
        commands(&link),
        [Command::ClosePanesStored { dir: dir.clone() }]
    );
    assert!(!acts(&screen).contains(&Action::ClosePanes));
    let _ = std::fs::remove_dir_all(root);
}

// ---- criteria editing ----

fn row<'a>(screen: &'a Verify, id: &str) -> &'a criteria::Row {
    screen
        .editor
        .rows
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("no row for {id}"))
}

/// AC-5, AC-6, L1-2: the only criterion left, though its source could be
/// removed, offers no 削除 (the engine keeps at least one), and says why.
#[test]
fn ac06_the_last_criterion_cannot_be_removed_and_its_button_says_why() {
    use noa_gpui_core::Widget as _;
    let tooltip = |screen: &Verify, id: &str| {
        let remove = widget_for(screen, &Action::RemoveCriterion(id.into())).unwrap();
        let text = screen
            .tree
            .get::<noa_gpui_core::widgets::Button>(remove)
            .and_then(|b| b.tooltip(noa_gpui_scene::Point::default()));
        (screen.tree.is_enabled(remove), text.unwrap_or_default())
    };
    let mut session = crate::demo::criteria_held();
    session.criteria.retain(|c| c.id == "AC-3");
    let (screen, _link) = live_with(session);
    let (enabled, text) = tooltip(&screen, "AC-3");
    assert!(!enabled, "{text}");
    assert!(text.contains("1件以上"), "{text}");
    // With another criterion beside it, it goes.
    let mut session = crate::demo::criteria_held();
    session
        .criteria
        .retain(|c| c.id == "AC-3" || c.id == "AC-1");
    let (screen, _link) = live_with(session);
    let (enabled, text) = tooltip(&screen, "AC-3");
    assert!(enabled, "{text}");
    assert_eq!(text, "この基準を外します");
}

#[test]
fn ac06_each_criteria_change_is_sent_as_one_edit() {
    let (mut screen, link) = live_with(crate::demo::criteria_held());
    assert_eq!(screen.tab, CenterTab::Criteria);
    // The person's line and the spec's cannot go; the judge's own can.
    for (id, removable) in [
        ("AC-1", false),
        ("AC-2", false),
        ("AC-3", true),
        ("AC-4", true),
    ] {
        let remove = widget_for(&screen, &Action::RemoveCriterion(id.into())).unwrap();
        assert_eq!(screen.tree.is_enabled(remove), removable, "{id}");
    }
    act(&mut screen, Action::RemoveCriterion("AC-1".into()));
    assert!(commands(&link).is_empty());
    act(&mut screen, Action::RemoveCriterion("AC-3".into()));
    // A statement edited and saved: only what changed is sent.
    let statement = row(&screen, "AC-3").statement;
    screen.tree.update::<TextArea, _>(statement, |f, cx| {
        f.set_text(cx, "OSC 7 がなくてもホームで開く")
    });
    act(&mut screen, Action::SaveCriterion("AC-3".into()));
    // Saving with nothing changed sends nothing.
    act(&mut screen, Action::SaveCriterion("AC-2".into()));
    act(&mut screen, Action::MoveCriterion("AC-2".into(), 0));
    // A new criterion.
    let add = screen.editor.add.as_ref().unwrap();
    let (s, h) = (add.statement, add.how);
    screen.tree.update::<TextArea, _>(s, |f, cx| {
        f.set_text(cx, "タブを閉じても他のタブの cwd は変わらない")
    });
    screen
        .tree
        .update::<TextArea, _>(h, |a, cx| a.set_text(cx, "三つ開いて一つ閉じ、残りで pwd"));
    act(&mut screen, Action::AddCriterion);
    let sent: Vec<Command> = commands(&link);
    assert_eq!(
        sent,
        [
            Command::EditCriteria {
                edit: CriteriaEdit::Remove { id: "AC-3".into() }
            },
            Command::EditCriteria {
                edit: CriteriaEdit::Edit {
                    id: "AC-3".into(),
                    statement: Some("OSC 7 がなくてもホームで開く".into()),
                    how: None,
                    priority: None,
                }
            },
            Command::EditCriteria {
                edit: CriteriaEdit::Move {
                    id: "AC-2".into(),
                    to: 0
                }
            },
            Command::EditCriteria {
                edit: CriteriaEdit::Add {
                    statement: "タブを閉じても他のタブの cwd は変わらない".into(),
                    how: "三つ開いて一つ閉じ、残りで pwd".into(),
                    priority: Priority::Must,
                }
            },
        ]
    );
    assert!(
        toasts(&screen)
            .iter()
            .any(|t| t.contains("AC-2 に変更はありません"))
    );
}

#[test]
fn starting_collects_unsaved_criteria_and_the_addition_after_switching_tabs() {
    let (mut screen, link) = live_with(crate::demo::criteria_held());
    let statement = row(&screen, "AC-1").statement;
    let how = row(&screen, "AC-2").how;
    screen
        .tree
        .update::<TextArea, _>(statement, |f, cx| f.set_text(cx, "新しい基準の文"));
    screen
        .tree
        .update::<TextArea, _>(how, |a, cx| a.set_text(cx, "新しい確かめ方"));
    let add = screen.editor.add.as_ref().unwrap();
    let (s, h) = (add.statement, add.how);
    screen
        .tree
        .update::<TextArea, _>(s, |f, cx| f.set_text(cx, "追加欄の基準"));
    screen
        .tree
        .update::<TextArea, _>(h, |a, cx| a.set_text(cx, "追加欄の確かめ方"));
    let session = screen.session.clone().unwrap();
    screen.editor.update_pending(&mut screen.tree, &session);
    assert!(
        labels_under(&screen.tree, screen.center_host)
            .iter()
            .any(|text| text.contains("未保存の変更 3件"))
    );
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    act(&mut screen, Action::StartVerify);
    let sent = commands(&link);
    let [Command::StartVerify { edits }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    let mut engine =
        verify::engine::Engine::resume((*session).clone(), Path::new(REPLY), Default::default());
    engine
        .handle(verify::engine::Input::UserStartVerify {
            edits: edits.clone(),
            at: 1_000_000,
        })
        .unwrap();
    let saved = engine.session();
    assert_eq!(saved.criterion("AC-1").unwrap().statement, "新しい基準の文");
    assert_eq!(saved.criterion("AC-2").unwrap().how, "新しい確かめ方");
    assert_eq!(saved.criteria.last().unwrap().statement, "追加欄の基準");
    assert_eq!(saved.criteria.last().unwrap().how, "追加欄の確かめ方");
    assert_eq!(saved.criteria_edits.len(), session.criteria_edits.len() + 3);
    assert!(saved.frozen_at.is_some());
    assert_eq!(
        screen.editor.pending_count(&screen.tree, &session),
        3,
        "keep drafts until the saved snapshot arrives"
    );
}

#[test]
fn invalid_unsaved_criteria_return_to_the_field_without_sending_any_edit() {
    let (mut screen, link) = live_with(crate::demo::criteria_held());
    let statement = row(&screen, "AC-1").statement;
    let how = row(&screen, "AC-2").how;
    screen
        .tree
        .update::<TextArea, _>(statement, |f, cx| f.set_text(cx, "保存を待つ文"));
    screen
        .tree
        .update::<TextArea, _>(how, |a, cx| a.set_text(cx, ""));
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    act(&mut screen, Action::StartVerify);
    assert!(commands(&link).is_empty());
    assert_eq!(screen.tab, CenterTab::Criteria);
    assert_eq!(screen.tree.focused(), Some(row(&screen, "AC-2").how));
    assert_eq!(
        screen
            .tree
            .get::<TextArea>(row(&screen, "AC-1").statement)
            .unwrap()
            .text(),
        "保存を待つ文"
    );
    assert!(
        toasts(&screen)
            .iter()
            .any(|text| text.contains("AC-2: 確かめ方"))
    );
}

#[test]
fn an_unfinished_addition_blocks_start_and_keeps_what_was_written() {
    for (statement, how, focus_statement) in
        [("追加の基準", "", false), ("", "追加の確かめ方", true)]
    {
        let (mut screen, link) = live_with(crate::demo::criteria_held());
        let add = screen.editor.add.as_ref().unwrap();
        let (s, h) = (add.statement, add.how);
        screen
            .tree
            .update::<TextArea, _>(s, |f, cx| f.set_text(cx, statement));
        screen
            .tree
            .update::<TextArea, _>(h, |a, cx| a.set_text(cx, how));
        act(&mut screen, Action::ShowTab(CenterTab::Report));
        act(&mut screen, Action::StartVerify);
        assert!(commands(&link).is_empty());
        let add = screen.editor.add.as_ref().unwrap();
        assert_eq!(
            screen.tree.focused(),
            Some(if focus_statement {
                add.statement
            } else {
                add.how
            })
        );
        assert_eq!(
            screen.tree.get::<TextArea>(add.statement).unwrap().text(),
            statement
        );
        assert_eq!(screen.tree.get::<TextArea>(add.how).unwrap().text(), how);
        assert!(
            toasts(&screen)
                .iter()
                .any(|text| text.contains("追加する基準:"))
        );
    }
}

#[test]
fn reverting_a_draft_then_leaving_the_tab_does_not_save_the_abandoned_text() {
    let (mut screen, link) = live_with(crate::demo::criteria_held());
    let session = screen.session.as_ref().unwrap().clone();
    let original = session.criterion("AC-1").unwrap().statement.clone();
    let statement = row(&screen, "AC-1").statement;
    screen
        .tree
        .update::<TextArea, _>(statement, |f, cx| f.set_text(cx, "取り消す編集"));
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    act(&mut screen, Action::ShowTab(CenterTab::Criteria));
    let statement = row(&screen, "AC-1").statement;
    screen
        .tree
        .update::<TextArea, _>(statement, |f, cx| f.set_text(cx, original.clone()));
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    act(&mut screen, Action::StartVerify);
    let sent = commands(&link);
    let [Command::StartVerify { edits }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    let mut engine =
        verify::engine::Engine::resume((*session).clone(), Path::new(REPLY), Default::default());
    let at = 1_000_000;
    let output = engine
        .handle(verify::engine::Input::UserStartVerify {
            edits: edits.clone(),
            at,
        })
        .unwrap();
    assert_eq!(
        engine.session().criterion("AC-1").unwrap().statement,
        original
    );
    assert_eq!(engine.session().criteria_edits, session.criteria_edits);
    assert_eq!(output.batches[0], [Event::CriteriaFrozen { at }]);
}

#[test]
fn starting_keeps_a_revert_made_while_an_individual_save_snapshot_is_in_flight() {
    use verify::engine::{Engine, Input};

    for snapshot_arrives in [false, true] {
        let initial = crate::demo::criteria_held();
        let original = initial.criterion("AC-1").unwrap().clone();
        let mut engine = Engine::resume(initial.clone(), Path::new(REPLY), Default::default());
        let (mut screen, link) = live_with(initial);
        let statement = row(&screen, "AC-1").statement;
        let how = row(&screen, "AC-1").how;
        screen
            .tree
            .update::<TextArea, _>(statement, |f, cx| f.set_text(cx, "先に保存した文"));
        screen
            .tree
            .update::<TextArea, _>(how, |a, cx| a.set_text(cx, "先に保存した確かめ方"));
        act(&mut screen, Action::SaveCriterion("AC-1".into()));
        let priority = row(&screen, "AC-1").priority;
        press_down(
            &mut screen,
            priority,
            &mut TextStore::new(Default::default()),
        );
        let sent = commands(&link);
        assert_eq!(sent.len(), 2);
        for command in sent {
            let Command::EditCriteria { edit } = command else {
                panic!("{command:?}");
            };
            engine
                .handle(Input::CriteriaEdit {
                    edit,
                    at: 1_000_000,
                })
                .unwrap();
        }
        // The runner has accepted both saves, but the fields still refer
        // to the earlier snapshot. Reverting is a new edit, not a no-op.
        screen.tree.update::<TextArea, _>(statement, |f, cx| {
            f.set_text(cx, original.statement.clone())
        });
        screen
            .tree
            .update::<TextArea, _>(how, |a, cx| a.set_text(cx, original.how.clone()));
        if snapshot_arrives {
            link.snapshots
                .send(snapshot(engine.session().clone(), None, 0))
                .unwrap();
            screen.poll_live(&mut TextStore::new(Default::default()));
            let statement = row(&screen, "AC-1").statement;
            assert_eq!(
                screen.tree.get::<TextArea>(statement).unwrap().text(),
                original.statement
            );
        }
        act(&mut screen, Action::ShowTab(CenterTab::Evidence));
        act(&mut screen, Action::StartVerify);
        let sent = commands(&link);
        let [Command::StartVerify { edits }] = sent.as_slice() else {
            panic!("{sent:?}");
        };
        let output = engine
            .handle(Input::UserStartVerify {
                edits: edits.clone(),
                at: 1_000_001,
            })
            .unwrap();
        let saved = engine.session().criterion("AC-1").unwrap();
        assert_eq!(saved.statement, original.statement);
        assert_eq!(saved.how, original.how);
        assert_eq!(saved.priority, Priority::Should);
        assert_eq!(
            output.batches[0].len(),
            2,
            "only the revert and freeze are logged"
        );
        assert!(matches!(output.batches[0][0], Event::CriteriaEdited { .. }));
        assert!(matches!(output.batches[0][1], Event::CriteriaFrozen { .. }));
    }
}

#[test]
fn a_priority_change_and_its_revert_are_sent_before_a_snapshot_arrives() {
    let (mut screen, link) = live_with(crate::demo::criteria_held());
    let mut text = TextStore::new(Default::default());
    let priority = row(&screen, "AC-1").priority;
    press_down(&mut screen, priority, &mut text);
    assert_eq!(
        commands(&link),
        [Command::EditCriteria {
            edit: CriteriaEdit::Edit {
                id: "AC-1".into(),
                statement: None,
                how: None,
                priority: Some(Priority::Should),
            }
        }]
    );
    Screen::dispatch(
        &mut screen,
        UiEvent::KeyDown {
            key: noa_gpui_core::Key::ArrowUp,
            modifiers: Default::default(),
        },
        &mut text,
    );
    assert_eq!(
        commands(&link),
        [Command::EditCriteria {
            edit: CriteriaEdit::Edit {
                id: "AC-1".into(),
                statement: None,
                how: None,
                priority: Some(Priority::Must),
            }
        }]
    );
}

#[test]
fn a_criterion_being_typed_survives_a_new_state_until_the_log_has_it() {
    let (mut screen, link) = live_with(crate::demo::criteria_held());
    let statement = row(&screen, "AC-5").statement;
    screen
        .tree
        .update::<TextArea, _>(statement, |f, cx| f.set_text(cx, "書きかけの基準"));
    // Another edit lands meanwhile: the screen is rebuilt.
    let mut next = crate::demo::criteria_held();
    next.rev += 1;
    link.snapshots
        .send(snapshot(next.clone(), None, 0))
        .unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    let statement = row(&screen, "AC-5").statement;
    assert_eq!(
        screen.tree.get::<TextArea>(statement).unwrap().text(),
        "書きかけの基準"
    );
    // Saved and logged: the field shows the log's text, the draft gone.
    next.criteria
        .iter_mut()
        .find(|c| c.id == "AC-5")
        .unwrap()
        .statement = "書きかけの基準".into();
    next.rev += 1;
    link.snapshots.send(snapshot(next, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(!screen.editor.drafts.contains_key("AC-5"));
}

#[test]
fn the_add_row_keeps_the_priority_chosen_across_a_tab_change() {
    let (mut screen, link) = live_with(crate::demo::criteria_held());
    let mut text = TextStore::new(Default::default());
    let add = screen.editor.add.as_ref().unwrap();
    let (s, h, p) = (add.statement, add.how, add.priority);
    screen
        .tree
        .update::<TextArea, _>(s, |f, cx| f.set_text(cx, "閉じたタブは復元できる"));
    screen
        .tree
        .update::<TextArea, _>(h, |a, cx| a.set_text(cx, "⇧⌘T で戻す"));
    press_down(&mut screen, p, &mut text);
    assert_eq!(screen.tree.get::<PopUpButton>(p).unwrap().selected(), 1);
    assert!(commands(&link).is_empty());
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    act(&mut screen, Action::ShowTab(CenterTab::Criteria));
    let p = screen.editor.add.as_ref().unwrap().priority;
    assert_eq!(screen.tree.get::<PopUpButton>(p).unwrap().selected(), 1);
    act(&mut screen, Action::AddCriterion);
    assert_eq!(
        commands(&link),
        [Command::EditCriteria {
            edit: CriteriaEdit::Add {
                statement: "閉じたタブは復元できる".into(),
                how: "⇧⌘T で戻す".into(),
                priority: Priority::Should,
            }
        }]
    );
}

#[test]
fn the_criteria_wait_for_confirmation_with_their_sources_and_a_start_button() {
    let screen = Verify::demo_criteria();
    let shown = labels_under(&screen.tree, screen.center_host);
    for expected in [
        "出典: あなた",
        "出典: 仕様 12 行目",
        "出典: 依頼",
        "出典: 推定",
        "変更済",
        "変更を保存して検証を開始",
    ] {
        assert!(shown.iter().any(|l| l == expected), "{expected}: {shown:?}");
    }
    assert!(acts(&screen).contains(&Action::StartVerify));
    // A stored one shows them read as they are.
    let root = temp("criteria-ro");
    let mut log = crate::demo::held_log();
    log.truncate(5);
    let dir = stored_log(&root, crate::demo::CRITERIA_ID, &log);
    let stored = Verify::stored(&dir).unwrap();
    assert!(stored.session.as_ref().unwrap().criteria_accepted);
    assert!(
        !acts(&stored)
            .iter()
            .any(|a| matches!(a, Action::SaveCriterion(_)))
    );
    let _ = std::fs::remove_dir_all(root);
}

// ---- 証跡を追加 ----

fn drop_files(screen: &mut Verify, files: &[&str]) {
    let mut text = TextStore::new(Default::default());
    Screen::dispatch(
        screen,
        UiEvent::Drop {
            pos: Default::default(),
            data: DragData::Files(files.iter().map(PathBuf::from).collect()),
        },
        &mut text,
    );
}

#[test]
fn dropped_media_waits_for_its_caption_and_is_attached_with_its_marks() {
    let (mut screen, link) = live_with(crate::demo::held());
    act(&mut screen, Action::SelectCriterion(Some("AC-1".into())));
    drop_files(&mut screen, &["/shots/rec.mov", "/shots/tab.png"]);
    assert!(!screen.tree.is_hidden(screen.attach.root));
    assert!(acts(&screen).contains(&Action::AttachSubmit));
    // The selected criterion is filled in; the caption is required.
    assert_eq!(
        screen
            .tree
            .get::<TextField>(screen.attach.shows)
            .unwrap()
            .text(),
        "AC-1"
    );
    act(&mut screen, Action::AttachSubmit);
    assert!(commands(&link).is_empty());
    let caption = screen.attach.caption;
    screen
        .tree
        .update::<TextArea, _>(caption, |a, cx| a.set_text(cx, "⌘T のあと $HOME"));
    let marks = screen.attach.marks;
    assert!(!screen.tree.is_hidden(marks), "a video takes marks");
    screen.tree.update::<TextArea, _>(marks, |a, cx| {
        a.set_text(cx, "00:06.5 新しいタブ\n00:04 ⌘T")
    });
    act(&mut screen, Action::AttachSubmit);
    assert!(commands(&link).is_empty(), "marks out of order");
    screen.tree.update::<TextArea, _>(marks, |a, cx| {
        a.set_text(cx, "00:04 ⌘T\n00:06.5 新しいタブ")
    });
    act(&mut screen, Action::AttachSubmit);
    assert_eq!(
        commands(&link),
        [Command::Attach(Box::new(Attachment {
            source: PathBuf::from("/shots/rec.mov"),
            caption: "⌘T のあと $HOME".into(),
            marks: vec![
                verify::model::types::Mark {
                    t_ms: 4_000,
                    note: "⌘T".into()
                },
                verify::model::types::Mark {
                    t_ms: 6_500,
                    note: "新しいタブ".into()
                },
            ],
            shows: vec!["AC-1".into()],
        }))]
    );
    // The next file comes up; an image takes no marks.
    assert!(!screen.tree.is_hidden(screen.attach.root));
    assert!(screen.tree.is_hidden(screen.attach.marks));
    act(&mut screen, Action::AttachCancel);
    assert!(screen.tree.is_hidden(screen.attach.root));
}

#[test]
fn media_is_attached_from_the_file_chooser_only_while_the_verification_runs() {
    let (mut screen, _link) = live_with(crate::demo::held());
    act(&mut screen, Action::ShowTab(CenterTab::Evidence));
    assert!(acts(&screen).contains(&Action::AttachEvidence));
    act(&mut screen, Action::AttachEvidence);
    let asked = Screen::take_file_dialogs(&mut screen);
    assert_eq!(asked.len(), 1);
    assert!(!asked[0].save);
    let mut text = TextStore::new(Default::default());
    Screen::file_dialog_finished(
        &mut screen,
        FileDialogResult::Opened(vec![PathBuf::from("/shots/a.png")]),
        &mut text,
    );
    assert!(!screen.tree.is_hidden(screen.attach.root));
    // Finished: nothing can be attached any more.
    let (mut done, _link) = live_with(crate::demo::session());
    act(&mut done, Action::ShowTab(CenterTab::Evidence));
    assert!(!acts(&done).contains(&Action::AttachEvidence));
    drop_files(&mut done, &["/shots/a.png"]);
    assert!(done.tree.is_hidden(done.attach.root));
    assert!(toasts(&done).iter().any(|t| t.contains("追加できます")));
    // Before round 1 neither.
    let (mut confirming, _link) = live_with(crate::demo::criteria_held());
    drop_files(&mut confirming, &["/shots/a.png"]);
    assert!(confirming.tree.is_hidden(confirming.attach.root));
}

#[test]
fn an_open_attach_form_keeps_its_text_but_cannot_add_once_the_verification_closes() {
    let (mut screen, link) = live_with(crate::demo::held());
    drop_files(&mut screen, &["/shots/tab.png"]);
    let caption = screen.attach.caption;
    screen
        .tree
        .update::<TextArea, _>(caption, |a, cx| a.set_text(cx, "新しいタブ"));
    assert!(acts(&screen).contains(&Action::AttachSubmit));
    assert!(screen.tree.is_hidden(screen.attach.closed));
    // The verdict arrives while the form is open.
    let mut closed = crate::demo::held();
    closed.closed = true;
    closed.rev += 1;
    link.snapshots.send(snapshot(closed, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(!screen.tree.is_hidden(screen.attach.root));
    assert!(!acts(&screen).contains(&Action::AttachSubmit));
    assert!(!screen.tree.is_enabled(screen.attach.submit));
    assert!(!screen.tree.is_hidden(screen.attach.closed));
    assert_eq!(
        screen.tree.get::<TextArea>(caption).unwrap().text(),
        "新しいタブ"
    );
    assert!(commands(&link).is_empty());
    act(&mut screen, Action::AttachCancel);
    assert!(screen.tree.is_hidden(screen.attach.root));
}

// ---- stored views ----

#[test]
fn a_stored_verification_opens_read_only_without_composer_or_pane_buttons() {
    let root = temp("ro");
    let dir = stored_demo(&root);
    let before = files_with_times(&dir);
    let screen = Verify::stored(&dir).unwrap();
    assert!(!store::report_path(&dir).exists());
    assert_eq!(files_with_times(&dir), before);
    assert!(screen.read_only);
    assert!(screen.tree.is_hidden(screen.composer.root));
    let a = acts(&screen);
    assert!(!a.iter().any(|a| matches!(a, Action::FocusPane(_))));
    assert!(!a.contains(&Action::Close));
    assert_eq!(screen.session.as_ref().unwrap().rounds.len(), 2);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_unreadable_log_is_refused() {
    let root = temp("bad");
    let dir = root.join("ver-x");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(store::EVENTS_FILE), "nope\n").unwrap();
    assert!(Verify::stored(&dir).err().unwrap().contains("を開けません"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_unfinished_verification_is_resumed_from_its_read_only_view_and_goes_live() {
    let root = temp("resume");
    let dir = stored_unfinished(&root);
    let (channel, link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    assert!(screen.read_only);
    assert!(acts(&screen).contains(&Action::ResumeShown));
    // It has no runner to say where its timeline posts stand.
    assert_eq!(
        commands(&link),
        [
            Command::Leave,
            Command::StoredTimeline {
                dir: dir.clone(),
                resend: false,
            }
        ]
    );
    act(&mut screen, Action::ResumeShown);
    assert_eq!(commands(&link), [Command::Resume { dir: dir.clone() }]);
    assert!(
        !acts(&screen).contains(&Action::ResumeShown),
        "offered twice"
    );
    let session = store::read_session(&dir).unwrap();
    link.snapshots.send(snapshot(session, None, 1)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(!screen.read_only);
    // Live again: ending it is offered, under 操作 with the other supplements.
    assert!(
        acts(&screen)
            .iter()
            .any(|a| matches!(a, Action::SetHold(_)))
    );
    act(&mut screen, Action::ToggleActions);
    assert!(acts(&screen).contains(&Action::Close));
    let done = stored_demo(&root);
    let (channel, _link) = Channel::fake();
    let mut screen = stored_ready(channel, &done);
    assert!(!acts(&screen).contains(&Action::ResumeShown));
    // It ran all its rounds and no runner holds it: rounds can be added.
    press_button(&mut screen, &Action::ToggleActions);
    assert!(acts(&screen).contains(&Action::Extend(1)));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn worktrees_of_a_stored_interrupted_verification_are_removed_on_demand() {
    let root = temp("worktrees");
    let dir = stored_unfinished(&root);
    let (channel, link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    let _ = commands(&link);
    assert!(acts(&screen).contains(&Action::RemoveWorktrees));
    // It cannot be taken back: it asks first, and Return and Escape keep
    // them.
    act(&mut screen, Action::RemoveWorktrees);
    assert_eq!(commands(&link), []);
    press(&mut screen, noa_gpui_core::Key::Escape);
    assert!(screen.worktrees_alert.is_none());
    act(&mut screen, Action::RemoveWorktrees);
    press(&mut screen, noa_gpui_core::Key::Enter);
    assert_eq!(commands(&link), []);
    // Chosen on purpose, they go.
    act(&mut screen, Action::RemoveWorktrees);
    press(&mut screen, noa_gpui_core::Key::Tab);
    press(&mut screen, noa_gpui_core::Key::Space);
    assert_eq!(commands(&link), [Command::RemoveWorktrees { dir }]);
    // The finished demo removed its own; the running one has its runner.
    let done = stored_demo(&root);
    let (channel, _link) = Channel::fake();
    assert!(!acts(&stored_ready(channel, &done)).contains(&Action::RemoveWorktrees));
    let (live, _link) = live_with(crate::demo::held());
    assert!(!acts(&live).contains(&Action::RemoveWorktrees));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_missing_report_is_rewritten_from_the_log_only_when_asked() {
    let root = temp("report");
    let dir = stored_demo(&root);
    let (channel, _link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    assert!(!store::report_path(&dir).exists());
    assert!(acts(&screen).contains(&Action::RegenerateReport));
    act(&mut screen, Action::RegenerateReport);
    let session = store::read_session(&dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(store::report_path(&dir)).unwrap(),
        store::report_text(&session)
    );
    assert!(!acts(&screen).contains(&Action::RegenerateReport));
    assert!(!store::is_busy(&dir), "the log stayed locked");
    let _ = std::fs::remove_dir_all(root);
}

/// Writes `log` as the log in `dir`, as another window's runner would.
fn rewrite_log(dir: &Path, log: &[Vec<Event>]) {
    std::fs::remove_file(dir.join(store::EVENTS_FILE)).unwrap();
    let mut store = Store::create(dir, &log[0]).unwrap();
    store.append_all(&log[1..]).unwrap();
}

/// The stored view's next look at its log and lock.
fn look_again(screen: &mut Verify) {
    screen.busy_checked = None;
    screen.poll_live(&mut TextStore::new(Default::default()));
}

/// The finished demo's log under the held demo's id (so it is the same
/// verification, finished).
fn held_finished_log() -> Vec<Vec<Event>> {
    let mut log = crate::demo::log();
    if let Event::Created { id, .. } = &mut log[0][0] {
        *id = verify::model::types::SessionId::new(crate::demo::HELD_ID);
    }
    log
}

#[test]
fn a_stored_verification_finished_elsewhere_drops_resume_and_probes_its_panes() {
    let root = temp("finished");
    let dir = stored_unfinished(&root);
    let (channel, link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    assert!(acts(&screen).contains(&Action::ResumeShown));
    let _ = commands(&link);
    rewrite_log(&dir, &held_finished_log());
    look_again(&mut screen);
    assert!(screen.session.as_ref().unwrap().closed);
    assert!(!acts(&screen).contains(&Action::ResumeShown));
    assert_eq!(commands(&link), [Command::ProbePanes { dir }]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_stored_verification_finished_while_it_was_being_shown_is_caught_at_the_next_look() {
    let root = temp("mid-show");
    let dir = stored_unfinished(&root);
    let finished = dir.clone();
    AFTER_STORED_READ.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            rewrite_log(&finished, &held_finished_log())
        }));
    });
    let (channel, _link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    assert!(!screen.session.as_ref().unwrap().closed);
    look_again(&mut screen);
    assert!(screen.session.as_ref().unwrap().closed);
    assert!(!acts(&screen).contains(&Action::ResumeShown));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_stored_verification_another_window_runs_shows_the_running_note() {
    let root = temp("held-note");
    let dir = stored_unfinished(&root);
    let held = Store::open(&dir).unwrap();
    let (channel, _link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    assert!(all_text(&screen).contains("検証の実行中です"));
    assert!(!acts(&screen).contains(&Action::ResumeShown));
    drop(held);
    look_again(&mut screen);
    assert!(!all_text(&screen).contains("検証の実行中です"));
    assert!(acts(&screen).contains(&Action::ResumeShown));
    let _ = std::fs::remove_dir_all(root);
}

// ---- 修正を依頼 ----

fn fix_actions(screen: &Verify) -> Vec<(AgentKind, FixScope)> {
    acts(screen)
        .into_iter()
        .filter_map(|a| match a {
            Action::RequestFix { agent, scope } => Some((agent, scope)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_verdict_offers_a_fix_of_its_failed_criteria_and_defects_by_every_agent() {
    let (screen, _link) = live_with_dirs(crate::demo::session(), Path::new(REPLY));
    let offered = fix_actions(&screen);
    for scope in [FixScope::FailedCriteria, FixScope::Defects] {
        for kind in AgentKind::ALL {
            assert!(
                offered.contains(&(kind, scope.clone())),
                "{kind:?} {scope:?}"
            );
        }
    }
    let text = all_text(&screen);
    assert!(text.contains("不合格の基準 1 件の修正:"), "{text}");
    assert!(text.contains("不具合 2 件の修正:"), "{text}");
    // Each button says who is asked, and its name says for what.
    assert!(text.contains("codex に依頼"), "{text}");
    let button = screen
        .actions
        .iter()
        .find(|(_, a)| {
            *a == Action::RequestFix {
                agent: AgentKind::Codex,
                scope: FixScope::Defects,
            }
        })
        .unwrap()
        .0;
    assert_eq!(
        screen.tree.accessible_label(button),
        Some("codex に依頼: 不具合 2 件の修正")
    );
}

#[test]
fn a_narrow_window_names_the_third_pane_by_what_it_shows() {
    let mut screen = Verify::demo_held();
    let mut text = TextStore::new(Default::default());
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    let names = labels_under(&screen.tree, screen.navigation);
    assert!(names.contains(&"判定・修正依頼".to_owned()), "{names:?}");
    screen.handle_action(Action::SelectCriterion(Some("AC-2".into())), &mut text);
    lay_out_with_text(&mut screen, SMALLEST, &mut text);
    let names = labels_under(&screen.tree, screen.navigation);
    assert!(names.contains(&"基準 AC-2".to_owned()), "{names:?}");
    assert_eq!(screen.compact_pane, 2);
    // Asked for on the command line, the criterion opens its pane.
    let asked = Verify::demo().with_view(None, Some("AC-2".into()));
    assert_eq!(asked.compact_pane, 2);
}

#[test]
fn a_fix_request_carries_the_failed_criteria_the_defects_and_the_store() {
    let (mut screen, link) = live_with_dirs(crate::demo::session(), Path::new(REPLY));
    act(
        &mut screen,
        Action::RequestFix {
            agent: AgentKind::Codex,
            scope: FixScope::FailedCriteria,
        },
    );
    act(
        &mut screen,
        Action::RequestFix {
            agent: AgentKind::Claude,
            scope: FixScope::Defects,
        },
    );
    let sent = commands(&link);
    let [Command::RequestFix(failed), Command::RequestFix(defects)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(failed.agent, AgentKind::Codex);
    assert_eq!(failed.criteria, ["AC-1"]);
    assert!(failed.defects.is_empty());
    assert_eq!(
        failed.dir,
        PathBuf::from("/data/noa/verifications/ver-demo")
    );
    assert_eq!(defects.defects, ["D1", "D2"]);
    assert!(defects.criteria.is_empty());
}

#[test]
fn a_selection_offers_a_fix_of_itself_only() {
    let (mut screen, link) = live_with_dirs(crate::demo::session(), Path::new(REPLY));
    act(&mut screen, Action::SelectCriterion(Some("AC-1".into())));
    let offered = fix_actions(&screen);
    assert_eq!(offered.len(), AgentKind::ALL.len());
    assert!(
        offered
            .iter()
            .all(|(_, scope)| *scope == FixScope::Criterion("AC-1".into()))
    );
    act(
        &mut screen,
        Action::RequestFix {
            agent: AgentKind::Agy,
            scope: FixScope::Criterion("AC-1".into()),
        },
    );
    act(&mut screen, Action::SelectDefect(Some("D2".into())));
    act(
        &mut screen,
        Action::RequestFix {
            agent: AgentKind::Agy,
            scope: FixScope::Defect("D2".into()),
        },
    );
    let sent = commands(&link);
    let [Command::RequestFix(criterion), Command::RequestFix(defect)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(
        (criterion.criteria.as_slice(), criterion.defects.len()),
        (&["AC-1".to_owned()][..], 0)
    );
    assert_eq!(defect.defects, ["D2"]);
    // A request for a selection no longer shown takes nothing.
    act(&mut screen, Action::SelectDefect(None));
    act(
        &mut screen,
        Action::RequestFix {
            agent: AgentKind::Agy,
            scope: FixScope::Defect("D2".into()),
        },
    );
    assert!(commands(&link).is_empty());
}

#[test]
fn no_fix_is_offered_while_the_agent_check_runs_or_in_a_headless_view() {
    let (mut screen, _link, _tx, mut text) = live_pending();
    screen.session = Some(Arc::new(crate::demo::session()));
    screen.rebuild(&mut text);
    assert!(fix_actions(&screen).is_empty());
    assert!(all_text(&screen).contains("インストール済みのエージェントを確認しています"));
    let root = temp("fix-headless");
    let screen = Verify::stored(&stored_demo(&root)).unwrap();
    assert!(fix_actions(&screen).is_empty());
    assert!(!all_text(&screen).contains("修正を依頼"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_stored_verification_in_the_live_window_can_be_fixed() {
    let root = temp("fix-live");
    let dir = stored_demo(&root);
    let (channel, link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    act(
        &mut screen,
        Action::RequestFix {
            agent: AgentKind::Claude,
            scope: FixScope::FailedCriteria,
        },
    );
    let sent: Vec<Command> = commands(&link)
        .into_iter()
        .filter(|c| matches!(c, Command::RequestFix(_)))
        .collect();
    let [Command::RequestFix(req)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(req.dir, dir);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_noa_older_than_0_9_13_gets_a_reason_instead_of_fix_buttons() {
    let (mut screen, link) = live_with_dirs(crate::demo::session(), Path::new(REPLY));
    for (seq, (version, offered)) in [("0.9.12", false), ("0.9.13", true), ("0.9.12", false)]
        .into_iter()
        .enumerate()
    {
        link.versions
            .send((seq as u64 + 1, version.to_owned()))
            .unwrap();
        screen.poll_live(&mut TextStore::new(Default::default()));
        assert_eq!(!fix_actions(&screen).is_empty(), offered, "{version}");
    }
    // An older connection's report arriving late does not win.
    link.versions.send((1, "0.9.13".to_owned())).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert!(fix_actions(&screen).is_empty());
}

// ---- 同じ設定で再検証 ----

/// The demo as if it had verified `repo`.
fn demo_in(repo: &Path) -> Session {
    let mut session = crate::demo::session();
    session.target.repo = repo.to_owned();
    session.target.paths = vec!["crates/".into(), "docs/a b.md".into()];
    session.verifiers[2].strategy = Some(Strategy::Custom {
        id: "custom".into(),
        text: "全ロケールで確かめる".into(),
    });
    session
}

fn panel_of(session: &Session) -> Vec<VerifierChoice> {
    session
        .verifiers
        .iter()
        .map(|p| VerifierChoice {
            agent: AgentChoice {
                kind: p.kind,
                setup: p.setup.clone(),
            },
            strategy: match p.strategy.as_ref().unwrap() {
                Strategy::Builtin { id } => StrategyChoice::Builtin(*id),
                Strategy::Custom { text, .. } => StrategyChoice::Custom(text.clone()),
            },
        })
        .collect()
}

#[test]
fn verifying_again_fills_the_start_view_with_the_frozen_criteria_and_the_verdict() {
    let repo = temp("again");
    let session = demo_in(&repo);
    let (mut screen, _link) = live_with(session.clone());
    assert!(acts(&screen).contains(&Action::VerifyAgain(None)));
    act(&mut screen, Action::VerifyAgain(None));
    assert!(screen.session.is_none());
    assert!(!screen.tree.is_hidden(screen.start.root));
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.target().unwrap(), session.target);
    assert_eq!(form.panel, panel_of(&session));
    assert_eq!(form.judge.kind, session.judge.kind);
    assert_eq!(form.max_rounds, session.max_rounds);
    assert_eq!(form.isolation, session.isolation);
    // The full criteria stay structured; their sources do not become
    // user-authored simply because this is a recheck.
    assert_eq!(form.recheck.as_ref().unwrap().criteria, session.criteria);
    assert_eq!(form.user_criteria(), session.user_criteria);
    assert!(form.confirm);
    // The request keeps what was asked and adds the verdict and blocking.
    assert!(form.request.starts_with(session.request.trim_end()));
    assert!(
        form.request
            .contains("（前回の検証 ver-demo の総合判定: 不合格）"),
        "{}",
        form.request
    );
    assert!(form.request.contains("- AC-1 [不合格]"), "{}", form.request);
    assert!(form.request.contains("- D1 [高]"), "{}", form.request);
    // Again after that: the earlier note gives way to the new one.
    let mut twice = session.clone();
    twice.request = form.request.clone();
    let again = start::Form::from_session(&twice).request;
    assert_eq!(again, form.request);
    assert_eq!(again.matches(start::AGAIN_MARK).count(), 1);
    assert_eq!(screen.tree.focused(), Some(screen.start.repo));
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn starting_the_filled_form_starts_the_same_verification_in_two_steps() {
    let repo = temp("again-start");
    let session = demo_in(&repo);
    let (mut screen, link) = live_with(session.clone());
    press_button(&mut screen, &Action::VerifyAgain(None));
    press_button(&mut screen, &Action::Start);
    let started: Vec<Command> = commands(&link)
        .into_iter()
        .filter(|c| matches!(c, Command::Start { .. }))
        .collect();
    let [
        Command::Start {
            target,
            panel,
            user_criteria,
            recheck,
            isolation,
            ..
        },
    ] = started.as_slice()
    else {
        panic!("{started:?}");
    };
    assert_eq!(**target, session.target);
    assert_eq!(*panel, panel_of(&session));
    assert_eq!(*user_criteria, session.user_criteria);
    assert_eq!(recheck.as_ref().unwrap().criteria, session.criteria);
    assert_eq!(*isolation, session.isolation);
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn a_verification_without_a_verdict_keeps_its_request_as_it_was() {
    let session = crate::demo::held();
    assert!(session.verdict().is_none());
    assert_eq!(start::Form::from_session(&session).request, session.request);
}

#[test]
fn rechecking_keeps_edited_methods_sources_priorities_and_order_until_confirmation() {
    let repo = temp("again-structured");
    let mut session = demo_in(&repo);
    session.confirm = false;
    session.criteria[0].how = "前回と同じ専用の手順".into();
    session.criteria[0].priority = Priority::Should;
    session.criteria[0].source = verify::model::types::CriterionSource::Spec { line: 12 };
    session.criteria[0].edited = true;
    session.criteria.reverse();
    let (mut screen, link) = live_with(session.clone());
    act(&mut screen, Action::VerifyAgain(None));
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.recheck.as_ref().unwrap().criteria, session.criteria);
    assert!(form.confirm);
    assert!(!screen.tree.is_enabled(screen.start.criteria));
    assert!(!screen.tree.is_enabled(screen.start.confirm));
    act(&mut screen, Action::Start);
    let sent = commands(&link);
    let Some(Command::Start {
        recheck, confirm, ..
    }) = sent.iter().find(|c| matches!(c, Command::Start { .. }))
    else {
        panic!("{sent:?}");
    };
    assert!(*confirm);
    assert_eq!(recheck.as_ref().unwrap().criteria, session.criteria);
    act(&mut screen, Action::NewVerification);
    let clean = start::read(&screen.tree, &screen.start);
    assert!(clean.recheck.is_none());
    assert!(screen.tree.is_enabled(screen.start.criteria));
    assert!(screen.tree.is_enabled(screen.start.confirm));
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn past_verifications_can_be_verified_again_from_the_list() {
    let mut screen = Verify::demo_start();
    let again: Vec<Action> = acts(&screen)
        .into_iter()
        .filter(|a| matches!(a, Action::VerifyAgain(Some(_))))
        .collect();
    let readable = screen.past.iter().filter(|l| l.summary.is_ok()).count();
    assert!(screen.past.len() > readable);
    assert_eq!(again.len(), readable);
    let Action::VerifyAgain(Some(dir)) = again[1].clone() else {
        unreachable!()
    };
    let stored = screen.load_stored(&dir).unwrap();
    act(&mut screen, again[1].clone());
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.kind, stored.target.kind);
    assert_eq!(form.panel, panel_of(&stored));
}

#[test]
fn a_refill_keeps_a_limit_raised_past_six() {
    let repo = temp("rounds");
    let mut session = demo_in(&repo);
    session.max_rounds = 9;
    let (mut screen, link) = live_with(session);
    act(&mut screen, Action::VerifyAgain(None));
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!((form.max_rounds, form.round_cap), (9, 9));
    act(&mut screen, Action::Start);
    let started: Vec<Command> = commands(&link)
        .into_iter()
        .filter(|c| matches!(c, Command::Start { .. }))
        .collect();
    let [
        Command::Start {
            max_rounds,
            round_cap,
            ..
        },
    ] = started.as_slice()
    else {
        panic!("{started:?}");
    };
    assert_eq!((*max_rounds, *round_cap), (9, 9));
    act(&mut screen, Action::NewVerification);
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.round_cap, verify::model::types::MAX_MAX_ROUNDS);
    let _ = std::fs::remove_dir_all(repo);
}

// ---- --repo ----

#[test]
fn the_focused_panes_directory_fills_the_repository() {
    let (channel, _link) = Channel::fake();
    let screen = live_ready(channel).with_place(Path::new("/Users/me/src/noa"));
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.repo, "/Users/me/src/noa");
    let clean = start::Form::for_kinds(&AgentKind::ALL);
    assert_eq!(form.panel, clean.panel);
    assert_eq!(form.kind, clean.kind);
}

#[test]
fn the_place_stays_when_the_agent_check_reports_later() {
    let (screen, _link, tx, mut text) = live_pending();
    let mut screen = screen.with_place(Path::new("/Users/me/src/noa"));
    report(&mut screen, &tx, found(&[AgentKind::Codex]), &mut text);
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.repo, "/Users/me/src/noa");
    assert!(
        form.panel
            .iter()
            .all(|row| row.agent.kind == AgentKind::Codex)
    );
}

// ---- 過去の検証をさらに表示 ----

fn stored_many(name: &str, log: &[Vec<Event>], base: usize, n: usize) -> PathBuf {
    let root = temp(name);
    for i in 0..n {
        stored_log(&root, &format!("ver-{}", base + i), log);
    }
    root
}

fn past_screen(root: &Path) -> (Verify, FakeLink) {
    let (channel, link) = Channel::fake();
    let mut screen = live_ready(channel);
    screen.past_root = Some(root.to_owned());
    screen.refresh_past();
    screen.rebuild(&mut TextStore::new(Default::default()));
    (screen, link)
}

#[test]
fn past_verifications_beyond_the_first_page_can_be_listed() {
    let n = start::PAST_LIMIT + 2;
    let root = stored_many("past", &crate::demo::log(), 1_000, n);
    let (mut screen, _link) = past_screen(&root);
    let listed = |screen: &Verify| {
        acts(screen)
            .iter()
            .filter(|a| matches!(a, Action::VerifyAgain(Some(_))))
            .count()
    };
    assert_eq!(listed(&screen), start::PAST_LIMIT);
    let text = labels_under(&screen.tree, screen.start.root).join(" ");
    assert!(
        text.contains(&format!("全 {n} 件のうち新しい {} 件", start::PAST_LIMIT)),
        "{text}"
    );
    act(&mut screen, Action::MorePast);
    assert_eq!(listed(&screen), n);
    assert!(!acts(&screen).contains(&Action::MorePast));
    assert!(screen.past.last().unwrap().dir.ends_with("ver-1000"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_short_past_list_offers_no_more() {
    let screen = Verify::demo_start();
    assert!(!acts(&screen).contains(&Action::MorePast));
}

#[test]
fn a_past_verification_that_could_not_be_read_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let root = stored_many("unreadable", &crate::demo::log(), 5_000, 2);
    let log = root.join("ver-5001").join(store::EVENTS_FILE);
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (mut screen, _link) = past_screen(&root);
    let row = |screen: &Verify| {
        screen
            .past
            .iter()
            .find(|l| l.dir.ends_with("ver-5001"))
            .unwrap()
            .summary
            .is_ok()
    };
    assert!(!row(&screen));
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    screen.refresh_past();
    assert!(row(&screen));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_start_view_scrolls_back_to_the_top_when_filled_again() {
    let mut screen = Verify::demo_start();
    screen
        .tree
        .update::<ScrollView, _>(screen.start.scroll, |s, cx| s.set_offset(cx, 2000.0));
    let again = acts(&screen)
        .into_iter()
        .find(|a| matches!(a, Action::VerifyAgain(Some(_))))
        .unwrap();
    press_button(&mut screen, &again);
    let offset = screen
        .tree
        .get::<ScrollView>(screen.start.scroll)
        .unwrap()
        .offset();
    assert_eq!(offset, 0.0);
}

// ---- more of review's, adapted ----

#[test]
fn a_shown_verification_whose_agent_is_gone_is_not_resumed_or_extended() {
    let root = temp("gone-shown");
    let dir = stored_unfinished(&root);
    let (channel, link) = Channel::fake();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut screen = Verify::live_stored(channel, rx, &dir);
    let mut text = TextStore::new(Default::default());
    let _ = commands(&link);
    report(&mut screen, &tx, found(&[AgentKind::Claude]), &mut text);
    act(&mut screen, Action::ResumeShown);
    act(&mut screen, Action::Extend(1));
    assert!(commands(&link).is_empty());
    assert!(!screen.extending);
    screen.detection = start::Detection::all_installed();
    act(&mut screen, Action::ResumeShown);
    assert_eq!(commands(&link), [Command::Resume { dir }]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn viewing_a_stored_verification_changes_no_file_in_its_folder() {
    let root = temp("ro-files");
    let dir = stored_demo(&root);
    // A stale report and a stray file are kept as they are.
    std::fs::write(store::report_path(&dir), "old report").unwrap();
    std::fs::write(dir.join("stray.json"), "{}").unwrap();
    let before = files_with_times(&dir);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let _ = Verify::stored(&dir).unwrap();
    let (channel, _link) = Channel::fake();
    let screen = stored_ready(channel, &dir);
    assert!(acts(&screen).contains(&Action::RegenerateReport));
    assert_eq!(files_with_times(&dir), before);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_change_that_could_not_be_read_is_read_at_a_later_look() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp("unread-change");
    let dir = stored_unfinished(&root);
    let (channel, _link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    rewrite_log(&dir, &held_finished_log());
    let log = dir.join(store::EVENTS_FILE);
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o000)).unwrap();
    look_again(&mut screen);
    assert!(!screen.session.as_ref().unwrap().closed);
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    look_again(&mut screen);
    assert!(screen.session.as_ref().unwrap().closed);
    assert!(!acts(&screen).contains(&Action::ResumeShown));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_report_written_before_the_writer_let_go_is_no_longer_offered_again() {
    let root = temp("late-report");
    let dir = stored_demo(&root);
    let (held, session) = Store::open(&dir).unwrap();
    let (channel, _link) = Channel::fake();
    let mut screen = stored_ready(channel, &dir);
    assert!(screen.report_stale);
    store::write_report(&dir, &store::report_text(&session)).unwrap();
    drop(held);
    look_again(&mut screen);
    assert!(screen.stored_free);
    assert!(!acts(&screen).contains(&Action::RegenerateReport));
    let _ = std::fs::remove_dir_all(root);
}

fn page_to_the_end(screen: &mut Verify, limit: usize) {
    for _ in 0..limit {
        if !acts(screen).contains(&Action::MorePast) {
            return;
        }
        act(screen, Action::MorePast);
    }
    panic!("さらに表示 never went away");
}

#[test]
fn more_past_verifications_reread_a_changed_log_and_ask_the_lock_again() {
    let n = start::PAST_LIMIT + 3;
    let root = stored_many("paging", &crate::demo::held_log(), 2_000, n);
    let (mut screen, _link) = past_screen(&root);
    let first = screen.past[0].dir.clone();
    assert!(!screen.past[0].summary.as_ref().unwrap().closed);
    rewrite_log(&first, &held_finished_log());
    let (_held, _) = Store::open(&screen.past[1].dir).unwrap();
    act(&mut screen, Action::MorePast);
    assert_eq!(screen.past.len(), n);
    assert!(screen.past[0].summary.as_ref().unwrap().closed);
    assert!(!acts(&screen).contains(&Action::ResumePast(first)));
    assert!(screen.past[1].summary.as_ref().unwrap().busy);
    let oldest = screen.past.last().unwrap().dir.clone();
    assert!(oldest.ends_with("ver-2000"));
    assert!(acts(&screen).contains(&Action::ResumePast(oldest)));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn past_verifications_added_or_gone_between_pages_end_without_gaps_or_doubles() {
    let log = crate::demo::log();
    let n = 2 * start::PAST_LIMIT + 1;
    let root = stored_many("paging-new", &log, 3_000, n);
    let (mut screen, _link) = past_screen(&root);
    stored_log(&root, "ver-9999", &log);
    page_to_the_end(&mut screen, 5);
    let dirs: Vec<PathBuf> = screen.past.iter().map(|l| l.dir.clone()).collect();
    assert_eq!(dirs.len(), n + 1);
    assert_eq!(screen.past_total, n + 1);
    let unique: BTreeSet<_> = dirs.iter().collect();
    assert_eq!(unique.len(), dirs.len());
    let _ = std::fs::remove_dir_all(&root);

    let root = stored_many("paging-gone", &log, 4_000, n);
    let (mut screen, _link) = past_screen(&root);
    let last = screen.past.last().unwrap().dir.clone();
    std::fs::remove_dir_all(&last).unwrap();
    page_to_the_end(&mut screen, 5);
    let dirs: Vec<PathBuf> = screen.past.iter().map(|l| l.dir.clone()).collect();
    assert_eq!(dirs.len(), n - 1);
    assert!(!dirs.contains(&last));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn focus_on_the_second_of_two_alike_buttons_stays_on_the_second() {
    // A selected criterion's row and the thread's 選択を解除 both clear the
    // selection; focus on the latter stays there through a rebuild.
    let (mut screen, link) = live_with(crate::demo::held());
    act(&mut screen, Action::SelectCriterion(Some("AC-2".into())));
    let clear = Action::SelectCriterion(None);
    let alike = |screen: &Verify| -> Vec<WidgetId> {
        screen
            .actions
            .iter()
            .filter(|(_, a)| *a == clear)
            .map(|(id, _)| *id)
            .collect()
    };
    assert_eq!(alike(&screen).len(), 2);
    screen.tree.set_focus(Some(alike(&screen)[1]));
    let mut next = crate::demo::held();
    next.rev += 1;
    link.snapshots.send(snapshot(next, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert_eq!(screen.tree.focused(), Some(alike(&screen)[1]));
}

#[test]
fn a_new_report_reference_does_not_steal_focus_from_the_same_key_in_the_thread() {
    let (mut screen, link) = live_with(crate::demo::held());
    act(&mut screen, Action::ShowTab(CenterTab::Report));
    act(&mut screen, Action::InspectCriterion("AC-1".into()));
    let key = screen
        .session
        .as_ref()
        .unwrap()
        .ruling("AC-1")
        .unwrap()
        .evidence[0]
        .clone();
    let action = Action::ShowEvidence(key.clone());
    let right_links = |screen: &Verify| -> Vec<WidgetId> {
        screen
            .actions
            .iter()
            .filter(|(id, a)| *a == action && screen.focus_scope(*id) == screen.right_host)
            .map(|(id, _)| *id)
            .collect()
    };
    let links = right_links(&screen);
    assert!(!links.is_empty());
    let last = links.len() - 1;
    screen.tree.set_focus(Some(links[last]));
    let mut next = crate::demo::held();
    next.request
        .push_str(&format!("\n{key} も確認してください"));
    next.rev += 1;
    link.snapshots.send(snapshot(next, None, 0)).unwrap();
    screen.poll_live(&mut TextStore::new(Default::default()));
    assert_eq!(screen.tree.focused(), Some(right_links(&screen)[last]));
}

#[test]
fn a_new_draft_survives_resending_an_instruction_already_in_the_log() {
    let earlier = "AC-2 も見て";
    let (mut screen, link) = live_with(with_intervention(crate::demo::held(), earlier));
    type_draft(&mut screen, earlier);
    act(&mut screen, Action::Send);
    assert_eq!(commands(&link).len(), 1);
    type_draft(&mut screen, "次は AC-5 も");
    act(&mut screen, Action::ShowTab(CenterTab::Defects));
    assert_eq!(draft(&screen), "次は AC-5 も");
}

#[test]
fn a_filter_that_hides_the_selected_defect_lets_it_go() {
    let (mut screen, _link) = live_with_dirs(crate::demo::session(), Path::new(REPLY));
    act(&mut screen, Action::SelectDefect(Some("D2".into())));
    act(&mut screen, Action::ToggleSeverity(Severity::High));
    assert_eq!(screen.selected, None);
    assert!(
        fix_actions(&screen)
            .iter()
            .all(|(_, s)| *s != FixScope::Defect("D2".into()))
    );
    act(&mut screen, Action::SelectDefect(Some("D1".into())));
    act(&mut screen, Action::ToggleCategory("conformance".into()));
    assert_eq!(screen.selected, Some(Selected::Defect("D1".into())));
}

// ---- auto-assign (docs/specs/auto-assign.md, unit U3) ----

/// A planner the fake was asked to start: its job, where its answer goes,
/// and its cancel flag.
struct Planned {
    job: Job,
    answer: std::sync::mpsc::Sender<Result<Assignment, PlanError>>,
    cancel: auto_assign::Cancel,
}

/// Puts a fake in place of the planner: nothing runs, and the test answers
/// on each planner's channel.
fn fake_planner(screen: &mut Verify) -> Rc<RefCell<Vec<Planned>>> {
    let planned = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&planned);
    screen.auto.set_plan(Box::new(move |job, _wake| {
        let (answer, rx) = std::sync::mpsc::channel();
        let cancel: auto_assign::Cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        sink.borrow_mut().push(Planned {
            job,
            answer,
            cancel: Arc::clone(&cancel),
        });
        Planning { rx, cancel }
    }));
    planned
}

/// A live screen with `kinds` installed, a fake planner, and a form that
/// can start (its repository a plain folder).
fn auto_ready(
    name: &str,
    kinds: &[AgentKind],
) -> (
    Verify,
    FakeLink,
    Rc<RefCell<Vec<Planned>>>,
    TextStore,
    PathBuf,
) {
    let repo = temp(name);
    let (mut screen, link, tx, mut text) = live_pending();
    let planned = fake_planner(&mut screen);
    report(&mut screen, &tx, found(kinds), &mut text);
    let form = start::Form {
        request: "新しいタブが cwd を引き継ぐ変更".into(),
        criteria: "新しいタブは cwd を引き継ぐ".into(),
        ..startable_form(&repo)
    };
    start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
    screen.poll_live(&mut text);
    (screen, link, planned, text, repo)
}

fn start_text(screen: &Verify) -> String {
    labels_under(&screen.tree, screen.start.root).join("\n")
}

/// The items of the menu the pull-down opens (opened, then closed).
fn auto_menu(screen: &mut Verify) -> Vec<String> {
    let menu = screen.auto.menu().expect("the pull-down is shown");
    screen.tree.set_focus(Some(menu));
    press(screen, noa_gpui_core::Key::Space);
    let items = screen
        .tree
        .overlays()
        .filter_map(|id| screen.tree.get::<noa_gpui_core::widgets::Menu>(id))
        .flat_map(|m| m.items().iter().map(|i| i.label().to_owned()))
        .collect();
    press(screen, noa_gpui_core::Key::Escape);
    items
}

/// Chooses the pull-down's item `index` from the keyboard.
fn choose_planner(screen: &mut Verify, index: usize) {
    let menu = screen.auto.menu().expect("the pull-down is shown");
    assert!(screen.tree.is_enabled(menu), "the pull-down is off");
    screen.tree.set_focus(Some(menu));
    press(screen, noa_gpui_core::Key::Space);
    for _ in 0..=index {
        press(screen, noa_gpui_core::Key::ArrowDown);
    }
    press(screen, noa_gpui_core::Key::Enter);
}

/// The planner's answer for a request with a judge and three verifiers,
/// read and checked as `auto_assign::run` would.
const ANSWER: &str = r#"Here you are:
```json
{"assignments":[
 {"slot":"judge","agent":"codex","model":"gpt-6.2-sol","effort":"high","reason":"判定は深い推論が要るため"},
 {"slot":"verifier-1","agent":"claude","model":"opus","effort":null,"reason":"仕様との突き合わせが得意なため"},
 {"slot":"verifier-2","agent":"agy","model":null,"effort":"medium","reason":"反証は別系統のモデルが良いため"},
 {"slot":"verifier-3","agent":"codex","model":"gpt-6-luna","effort":"low","reason":"回帰の確認は定型的なため"}
]}
```"#;

fn answer_for(planned: &Planned, request: &auto_assign::Request, text: &str) -> Assignment {
    let raw = auto_assign::parse(text).unwrap();
    auto_assign::validate(raw, request, &planned.job.planner, &*planned.job.check).unwrap()
}

/// The first planner's job turned into its request, and its answer.
fn answered(planned: &Rc<RefCell<Vec<Planned>>>, at: usize) -> (auto_assign::Request, Planned) {
    let mut planned = planned.borrow_mut();
    let mut one = planned.remove(at);
    let request = std::mem::replace(&mut one.job.request, Box::new(|| unreachable!()))();
    (request, one)
}

#[test]
fn auto_the_pull_down_offers_only_the_installed_planners_and_says_why_it_is_off() {
    // While the check runs, the pull-down is there but off.
    let (mut screen, _link, tx, mut text) = live_pending();
    let menu = screen.auto.menu().unwrap();
    assert!(!screen.tree.is_enabled(menu));
    // codex and agy installed: only codex plans (agy never does, Q9).
    report(
        &mut screen,
        &tx,
        found(&[AgentKind::Codex, AgentKind::Agy]),
        &mut text,
    );
    // An empty repository: the form cannot be read, the note says why.
    let menu = screen.auto.menu().unwrap();
    assert!(!screen.tree.is_enabled(menu));
    assert!(
        start_text(&screen).contains("自動で割り当てるには: リポジトリを指定してください"),
        "{}",
        start_text(&screen)
    );
    let repo = temp("auto-menu");
    start::fill(
        &mut screen.tree,
        &mut screen.start,
        &startable_form(&repo),
        &mut text,
    );
    screen.poll_live(&mut text);
    assert!(screen.tree.is_enabled(screen.auto.menu().unwrap()));
    assert!(!start_text(&screen).contains("自動で割り当てるには"));
    assert_eq!(auto_menu(&mut screen), ["codex で決める"]);

    let (mut all, _link, _planned, _text, other) = auto_ready("auto-menu-all", &AgentKind::ALL);
    assert_eq!(auto_menu(&mut all), ["claude で決める", "codex で決める"]);

    let (mut agy, _link, _planned, _text, third) = auto_ready("auto-menu-agy", &[AgentKind::Agy]);
    assert!(!agy.tree.is_enabled(agy.auto.menu().unwrap()));
    assert!(
        start_text(&agy).contains("自動割り当てに使えるエージェントがインストールされていません")
    );
    assert!(auto_menu(&mut agy).is_empty());
    for dir in [repo, other, third] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn auto_a_valid_assignment_fills_every_row_and_shows_each_reason() {
    let (mut screen, link, planned, mut text, repo) = auto_ready("auto-fill", &AgentKind::ALL);
    let before = start::read(&screen.tree, &screen.start);
    choose_planner(&mut screen, 0);
    assert_eq!(planned.borrow().len(), 1);
    // While it decides: the caption and 中止, the form and 検証を開始 stay.
    let shown = start_text(&screen);
    assert!(
        shown.contains("claude (sonnet · medium) が割り当てを決めています…"),
        "{shown}"
    );
    assert!(acts(&screen).contains(&Action::AutoCancel));
    assert!(screen.auto.menu().is_none());
    assert!(screen.tree.is_enabled(screen.start.start_button));

    let (request, planned) = answered(&planned, 0);
    assert_eq!(planned.job.planner.agent, "claude");
    assert_eq!(planned.job.cwd, repo);
    let slots: Vec<(&str, &str)> = request
        .slots
        .iter()
        .map(|s| (s.id.as_str(), s.role.as_str()))
        .collect();
    assert_eq!(slots.len(), 4);
    assert_eq!(slots[0].0, "judge");
    assert!(
        slots[0]
            .1
            .starts_with("judge: writes the acceptance criteria")
    );
    assert_eq!(
        slots[2],
        ("verifier-2", "verifier using the strategy '反証'")
    );
    assert_eq!(request.widget, "verify");
    let agents: Vec<&str> = request
        .candidates
        .iter()
        .map(|c| c.agent.as_str())
        .collect();
    assert_eq!(agents, ["claude", "codex", "agy"]);
    assert!(request.content.contains("新しいタブが cwd を引き継ぐ変更"));
    assert!(request.content.contains("- 新しいタブは cwd を引き継ぐ"));
    // Not a git repository: no diff summary, said so.
    assert!(request.content.contains("(diff summary unavailable)"));

    let assignment = answer_for(&planned, &request, ANSWER);
    planned.answer.send(Ok(assignment)).unwrap();
    screen.poll_live(&mut text);
    let form = start::read(&screen.tree, &screen.start);
    assert_eq!(form.judge.label(), "codex (gpt-6.2-sol · high)");
    let rows: Vec<String> = form.panel.iter().map(|r| r.agent.label()).collect();
    assert_eq!(
        rows,
        ["claude (opus)", "agy (medium)", "codex (gpt-6-luna · low)"]
    );
    // Only the agents changed: the strategies and everything else stay.
    let strategies = |f: &start::Form| {
        f.panel
            .iter()
            .map(|r| r.strategy.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(strategies(&form), strategies(&before));
    assert_eq!(
        (form.request.as_str(), form.repo.as_str()),
        (before.request.as_str(), before.repo.as_str())
    );
    let shown = start_text(&screen);
    for line in [
        "自動割り当て（claude (sonnet · medium) が決定）— 内容を確認して「受け入れ基準を作成」を押してください",
        "判定役: codex (gpt-6.2-sol · high) — 判定は深い推論が要るため",
        "検証者 1: claude (opus) — 仕様との突き合わせが得意なため",
        "検証者 2: agy (medium) — 反証は別系統のモデルが良いため",
        "検証者 3: codex (gpt-6-luna · low) — 回帰の確認は定型的なため",
    ] {
        assert!(shown.contains(line), "{line}\n---\n{shown}");
    }
    assert!(!shown.contains("（手動で変更）"));
    assert!(screen.auto.menu().is_some(), "the pull-down is back");
    assert!(commands(&link).is_empty(), "a fill starts nothing (D1)");
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_a_failure_leaves_the_rows_and_names_its_cause() {
    let (mut screen, link, planned, mut text, repo) = auto_ready("auto-fail", &AgentKind::ALL);
    let before = start::read(&screen.tree, &screen.start);
    choose_planner(&mut screen, 0);
    let (_, first) = answered(&planned, 0);
    first.answer.send(Err(PlanError::Timeout(180))).unwrap();
    screen.poll_live(&mut text);
    assert_eq!(start::read(&screen.tree, &screen.start), before);
    let shown = start_text(&screen);
    assert!(
        shown.contains(
            "自動割り当てに失敗しました: claude (sonnet · medium) が 180 秒以内に割り当てを返しませんでした。手動で選ぶか、別のエージェントで決めてください"
        ),
        "{shown}"
    );
    // An invalid answer (a verifier left out) is refused whole, and the
    // other planner can be asked.
    choose_planner(&mut screen, 1);
    let (request, second) = answered(&planned, 0);
    assert_eq!(second.job.planner.agent, "codex");
    let raw = auto_assign::parse(
        r#"{"assignments":[{"slot":"judge","agent":"claude","model":null,"effort":null,"reason":"r"}]}"#,
    )
    .unwrap();
    let invalid =
        auto_assign::validate(raw, &request, &second.job.planner, &*second.job.check).unwrap_err();
    second.answer.send(Err(invalid)).unwrap();
    screen.poll_live(&mut text);
    assert_eq!(start::read(&screen.tree, &screen.start), before);
    let shown = start_text(&screen);
    assert!(
        shown.contains(
            "自動割り当てに失敗しました: codex (gpt-6.2-sol · medium) の割り当てが不正です: verifier-1 の割り当てがありません"
        ),
        "{shown}"
    );
    assert!(commands(&link).is_empty());
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_an_answer_after_the_rows_changed_is_not_put_in() {
    let (mut screen, _link, planned, mut text, repo) = auto_ready("auto-stale", &AgentKind::ALL);
    choose_planner(&mut screen, 0);
    // The person picks another judge while the planner decides.
    let judge = screen.start.judge;
    press_down(&mut screen, judge, &mut text);
    let edited = start::read(&screen.tree, &screen.start);
    assert_eq!(edited.judge.kind, AgentKind::Codex);
    let (request, one) = answered(&planned, 0);
    let assignment = answer_for(
        &one,
        &request,
        &ANSWER.replace(
            r#""agent":"codex","model":"gpt-6.2-sol""#,
            r#""agent":"agy","model":null"#,
        ),
    );
    one.answer.send(Ok(assignment)).unwrap();
    screen.poll_live(&mut text);
    assert_eq!(start::read(&screen.tree, &screen.start), edited);
    assert!(start_text(&screen).contains(
        "割り当て中にエージェントの選択が変わったため反映しませんでした。もう一度「自動で割り当て」を押してください"
    ));
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_the_start_records_the_unchanged_picks_and_the_overridden_slots() {
    let (mut screen, link, planned, mut text, repo) = auto_ready("auto-start", &AgentKind::ALL);
    choose_planner(&mut screen, 0);
    let (request, one) = answered(&planned, 0);
    one.answer
        .send(Ok(answer_for(&one, &request, ANSWER)))
        .unwrap();
    screen.poll_live(&mut text);
    // Verifier 1 is changed by hand after the fill (claude to codex).
    let row = screen.start.panel[0].kind;
    press_down(&mut screen, row, &mut text);
    screen.poll_live(&mut text);
    let shown = start_text(&screen);
    assert!(
        shown.contains("検証者 1: claude (opus) — 仕様との突き合わせが得意なため（手動で変更）"),
        "{shown}"
    );
    assert!(shown.contains("検証者 2: agy (medium) — 反証は別系統のモデルが良いため\n"));
    act(&mut screen, Action::Start);
    let sent = commands(&link);
    let [Command::Start { auto, panel, .. }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    let AutoRecord {
        planner,
        picks,
        overridden,
        at,
    } = auto.clone().expect("the start carries the assignment");
    assert_eq!(planner, "claude (sonnet · medium)");
    assert!(at > 0);
    let slots: Vec<&str> = picks.iter().map(|p| p.slot.as_str()).collect();
    assert_eq!(slots, ["judge", "verifier-2", "verifier-3"]);
    assert_eq!(picks[0].reason, "判定は深い推論が要るため");
    assert_eq!(overridden, ["verifier-1"]);
    assert_eq!(
        panel[0].agent.kind,
        AgentKind::Codex,
        "the hand-made pick starts"
    );
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_cancel_and_a_start_while_deciding_stop_the_planner() {
    let (mut screen, link, planned, mut text, repo) = auto_ready("auto-cancel", &AgentKind::ALL);
    let before = start::read(&screen.tree, &screen.start);
    choose_planner(&mut screen, 0);
    press_button(&mut screen, &Action::AutoCancel);
    assert!(
        planned.borrow()[0]
            .cancel
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(screen.auto.menu().is_some());
    assert!(!start_text(&screen).contains("が割り当てを決めています"));
    // What the cancelled planner says late is never read.
    let (request, late) = answered(&planned, 0);
    let _ = late.answer.send(Ok(answer_for(&late, &request, ANSWER)));
    screen.poll_live(&mut text);
    assert_eq!(start::read(&screen.tree, &screen.start), before);
    assert!(!start_text(&screen).contains("自動割り当て（"));

    // 検証を開始 while it decides starts the rows as they are.
    choose_planner(&mut screen, 1);
    act(&mut screen, Action::Start);
    assert!(
        planned.borrow()[0]
            .cancel
            .load(std::sync::atomic::Ordering::Acquire)
    );
    let sent = commands(&link);
    let [Command::Start { auto, judge, .. }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(*auto, None);
    assert_eq!(*judge, before.judge);
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_verify_again_refills_without_the_assignment() {
    let root = temp("auto-again");
    let dir = stored_demo(&root);
    let (mut screen, link, planned, mut text, repo) =
        auto_ready("auto-again-repo", &AgentKind::ALL);
    choose_planner(&mut screen, 0);
    let (request, one) = answered(&planned, 0);
    one.answer
        .send(Ok(answer_for(&one, &request, ANSWER)))
        .unwrap();
    screen.poll_live(&mut text);
    assert!(start_text(&screen).contains("自動割り当て（"));
    act(&mut screen, Action::VerifyAgain(Some(dir)));
    screen.poll_live(&mut text);
    assert!(!start_text(&screen).contains("自動割り当て（"));
    let form = start::Form {
        repo: repo.display().to_string(),
        ..start::read(&screen.tree, &screen.start)
    };
    start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
    act(&mut screen, Action::Start);
    let sent = commands(&link);
    let [Command::Start { auto, .. }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(*auto, None, "a run set up again is manual (L1-7)");
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_a_stored_log_keeps_its_record_and_one_without_it_still_loads() {
    let record = AutoRecord {
        planner: "codex (gpt-6.2-sol · medium)".into(),
        at: 42,
        picks: vec![auto_assign::Pick {
            slot: "judge".into(),
            agent: "claude".into(),
            model: Some("opus".into()),
            effort: None,
            reason: "判定役には強いモデル".into(),
        }],
        overridden: vec!["verifier-1".into(), "verifier-2".into()],
    };
    let with = temp("auto-store-with");
    let mut log = crate::demo::log();
    let Event::Created { auto, .. } = &mut log[0][0] else {
        panic!("the log starts with its created event");
    };
    *auto = Some(record.clone());
    let dir = stored_log(&with, crate::demo::DONE_ID, &log);
    let first = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert!(
        first.lines().next().unwrap().contains(r#""auto":{"#),
        "{first}"
    );
    let session = store::read_session(&dir).unwrap();
    assert_eq!(session.auto, Some(record));

    let without = temp("auto-store-without");
    let dir = stored_demo(&without);
    let first = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert!(!first.lines().next().unwrap().contains(r#""auto""#));
    assert_eq!(store::read_session(&dir).unwrap().auto, None);
    for root in [with, without] {
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn auto_a_failed_or_cancelled_replan_keeps_the_fill_already_made() {
    let (mut screen, link, planned, mut text, repo) = auto_ready("auto-replan", &AgentKind::ALL);
    choose_planner(&mut screen, 0);
    let (request, one) = answered(&planned, 0);
    one.answer
        .send(Ok(answer_for(&one, &request, ANSWER)))
        .unwrap();
    screen.poll_live(&mut text);
    let filled = start::read(&screen.tree, &screen.start);
    let heading = "自動割り当て（claude (sonnet · medium) が決定）";
    // codex is asked again and runs out of time: the rows the first fill
    // made and its block stay, under the failure.
    choose_planner(&mut screen, 1);
    assert!(start_text(&screen).contains(heading));
    let (_, second) = answered(&planned, 0);
    second.answer.send(Err(PlanError::Timeout(180))).unwrap();
    screen.poll_live(&mut text);
    assert_eq!(start::read(&screen.tree, &screen.start), filled);
    let shown = start_text(&screen);
    assert!(
        shown.contains(
            "自動割り当てに失敗しました: codex (gpt-6.2-sol · medium) が 180 秒以内に割り当てを返しませんでした"
        ),
        "{shown}"
    );
    assert!(shown.contains(heading), "{shown}");
    assert!(shown.contains("判定役: codex (gpt-6.2-sol · high) — 判定は深い推論が要るため\n"));
    // A third attempt, cancelled: the same.
    choose_planner(&mut screen, 0);
    press_button(&mut screen, &Action::AutoCancel);
    assert!(start_text(&screen).contains(heading));
    act(&mut screen, Action::Start);
    let sent = commands(&link);
    let [Command::Start { auto, .. }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    let record = auto.clone().expect("the fill made before is recorded");
    assert_eq!(record.planner, "claude (sonnet · medium)");
    let slots: Vec<&str> = record.picks.iter().map(|p| p.slot.as_str()).collect();
    assert_eq!(slots, ["judge", "verifier-1", "verifier-2", "verifier-3"]);
    assert!(record.overridden.is_empty());
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_a_changed_strategy_or_a_removed_row_is_a_change_of_that_row_only() {
    let (mut screen, link, planned, mut text, repo) = auto_ready("auto-rows", &AgentKind::ALL);
    choose_planner(&mut screen, 0);
    let (request, one) = answered(&planned, 0);
    // Verifiers 1 and 2 get the same agent, model and effort.
    let alike = ANSWER.replace(
        r#""agent":"agy","model":null,"effort":"medium""#,
        r#""agent":"claude","model":"opus","effort":null"#,
    );
    one.answer
        .send(Ok(answer_for(&one, &request, &alike)))
        .unwrap();
    screen.poll_live(&mut text);
    // Verifier 3's strategy goes from 回帰 to the next one: its reason
    // was given for 回帰.
    let strategy = screen.start.panel[2].strategy;
    press_down(&mut screen, strategy, &mut text);
    assert_ne!(
        start::read(&screen.tree, &screen.start).panel[2].strategy,
        StrategyChoice::Builtin(BuiltinStrategy::Regression)
    );
    screen.poll_live(&mut text);
    let shown = start_text(&screen);
    assert!(
        shown.contains(
            "検証者 3: codex (gpt-6-luna · low) — 回帰の確認は定型的なため（手動で変更）"
        ),
        "{shown}"
    );
    // Verifier 1's row goes, and verifier 2's, alike, moves up into its
    // place: it keeps its own pick and takes none of the removed row's.
    act(&mut screen, Action::RemovePanelRow(0));
    screen.poll_live(&mut text);
    let shown = start_text(&screen);
    assert!(
        shown.contains("検証者 1: claude (opus) — 仕様との突き合わせが得意なため（手動で変更）"),
        "{shown}"
    );
    assert!(
        shown.contains("検証者 2: claude (opus) — 反証は別系統のモデルが良いため\n"),
        "{shown}"
    );
    act(&mut screen, Action::Start);
    let sent = commands(&link);
    let [Command::Start { auto, .. }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    let record = auto.clone().expect("the start carries the assignment");
    let slots: Vec<&str> = record.picks.iter().map(|p| p.slot.as_str()).collect();
    assert_eq!(slots, ["judge", "verifier-2"]);
    assert_eq!(record.picks[1].reason, "反証は別系統のモデルが良いため");
    assert_eq!(record.overridden, ["verifier-1", "verifier-3"]);
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn auto_opening_a_past_verification_while_deciding_stops_the_planner() {
    let root = temp("auto-open-past");
    let dir = stored_demo(&root);
    let (mut screen, link, planned, mut text, repo) =
        auto_ready("auto-open-past-repo", &AgentKind::ALL);
    choose_planner(&mut screen, 0);
    act(&mut screen, Action::OpenPast(dir));
    assert!(screen.session.is_some(), "the stored verification is shown");
    assert!(
        planned.borrow()[0]
            .cancel
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(!matches!(
        screen.auto.state,
        auto::AutoState::Running { .. }
    ));
    // What it says late is never read.
    let (request, late) = answered(&planned, 0);
    let _ = late.answer.send(Ok(answer_for(&late, &request, ANSWER)));
    screen.poll_live(&mut text);
    act(&mut screen, Action::NewVerification);
    screen.poll_live(&mut text);
    assert!(screen.auto.menu().is_some(), "the pull-down is back");
    assert!(!start_text(&screen).contains("自動割り当て（"));
    assert!(!start_text(&screen).contains("が割り当てを決めています"));
    assert_eq!(
        start::read(&screen.tree, &screen.start).judge,
        start::Form::for_kinds(screen.start.kinds()).judge
    );
    assert!(
        !commands(&link)
            .iter()
            .any(|c| matches!(c, Command::Start { .. }))
    );
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(repo);
}

/// The pull-down and 中止 are made once and kept: planning hides one and
/// shows the other. Hiding the focused one does not drop focus: choosing a
/// planner from the keyboard puts it on 中止, and 中止, a result or a
/// failure put it back on the pull-down. A planner ending while focus is
/// in another control leaves it there.
#[test]
fn auto_focus_follows_the_control_shown_in_place_of_the_focused_one() {
    let (mut screen, _link, planned, mut text, repo) = auto_ready("auto-focus", &AgentKind::ALL);
    let menu = screen.auto.menu().expect("the pull-down is shown");

    choose_planner(&mut screen, 0);
    let stop = widget_for(&screen, &Action::AutoCancel).expect("中止 is shown");
    assert_eq!(screen.tree.focused(), Some(stop), "planning: focus on 中止");
    // 中止 pressed from the keyboard, where focus already is.
    press(&mut screen, noa_gpui_core::Key::Space);
    assert!(
        planned.borrow()[0]
            .cancel
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(screen.auto.menu(), Some(menu), "the same pull-down is back");
    assert_eq!(
        screen.tree.focused(),
        Some(menu),
        "stopped: focus on the pull-down"
    );

    choose_planner(&mut screen, 0);
    assert_eq!(widget_for(&screen, &Action::AutoCancel), Some(stop));
    assert_eq!(screen.tree.focused(), Some(stop));
    let (request, one) = answered(&planned, 1);
    one.answer
        .send(Ok(answer_for(&one, &request, ANSWER)))
        .unwrap();
    screen.poll_live(&mut text);
    assert!(start_text(&screen).contains("自動割り当て（"), "filled");
    assert_eq!(
        screen.tree.focused(),
        Some(menu),
        "filled: focus on the pull-down"
    );

    choose_planner(&mut screen, 0);
    let (_, one) = answered(&planned, 1);
    one.answer.send(Err(PlanError::Spawn("x".into()))).unwrap();
    screen.poll_live(&mut text);
    assert!(start_text(&screen).contains("自動割り当てに失敗しました"));
    assert_eq!(
        screen.tree.focused(),
        Some(menu),
        "failed: focus on the pull-down"
    );

    // Focus moved to the repository field while planning stays there when
    // the planner ends.
    choose_planner(&mut screen, 0);
    assert_eq!(screen.tree.focused(), Some(stop));
    screen.tree.set_focus(Some(screen.start.repo));
    let (request, one) = answered(&planned, 1);
    one.answer
        .send(Ok(answer_for(&one, &request, ANSWER)))
        .unwrap();
    screen.poll_live(&mut text);
    assert!(!matches!(
        screen.auto.state,
        auto::AutoState::Running { .. }
    ));
    assert_eq!(screen.tree.focused(), Some(screen.start.repo));
    let _ = std::fs::remove_dir_all(repo);
}

/// A rebuild while the pull-down's menu is open keeps the pull-down, so
/// the item chosen after it still starts that planner.
#[test]
fn auto_a_rebuild_while_the_menu_is_open_keeps_the_chosen_item() {
    let (mut screen, _link, planned, mut text, repo) =
        auto_ready("auto-open-menu", &AgentKind::ALL);
    let menu = screen.auto.menu().expect("the pull-down is shown");
    screen.tree.set_focus(Some(menu));
    press(&mut screen, noa_gpui_core::Key::Space);
    assert!(
        screen.tree.overlays().any(|id| screen
            .tree
            .get::<noa_gpui_core::widgets::Menu>(id)
            .is_some()),
        "the menu is open"
    );
    screen.rebuild(&mut text);
    screen.poll_live(&mut text);
    assert_eq!(screen.auto.menu(), Some(menu));
    press(&mut screen, noa_gpui_core::Key::ArrowDown);
    press(&mut screen, noa_gpui_core::Key::ArrowDown);
    press(&mut screen, noa_gpui_core::Key::Enter);
    let planned = planned.borrow();
    assert_eq!(planned.len(), 1, "the chosen item started a planner");
    assert_eq!(planned[0].job.planner.agent, "codex");
    let _ = std::fs::remove_dir_all(repo);
}

/// Resuming an unfinished past verification while a planner decides
/// leaves the start view: the planner stops, as for 検証を開始.
#[test]
fn auto_resuming_a_past_verification_while_deciding_stops_the_planner() {
    let root = temp("auto-resume-past");
    let dir = stored_unfinished(&root);
    let (mut screen, link, planned, mut text, repo) =
        auto_ready("auto-resume-past-repo", &AgentKind::ALL);
    choose_planner(&mut screen, 0);
    act(&mut screen, Action::ResumePast(dir.clone()));
    assert_eq!(commands(&link), [Command::Resume { dir: dir.clone() }]);
    assert!(
        planned.borrow()[0]
            .cancel
            .load(std::sync::atomic::Ordering::Acquire),
        "the planner was not cancelled"
    );
    assert!(!matches!(
        screen.auto.state,
        auto::AutoState::Running { .. }
    ));
    // The resumed verification comes up; the late answer is never read.
    let session = store::read_session(&dir).unwrap();
    link.snapshots.send(snapshot(session, None, 0)).unwrap();
    let (request, late) = answered(&planned, 0);
    let _ = late.answer.send(Ok(answer_for(&late, &request, ANSWER)));
    screen.poll_live(&mut text);
    assert!(
        screen.session.is_some(),
        "the resumed verification is shown"
    );
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn refilling_a_past_session_clears_an_unrelated_task_handoff() {
    let mut screen = Verify::demo();
    screen.start_origin = Some(task_links::OriginHint {
        base: "b".repeat(40),
        repo: PathBuf::from("/unrelated"),
        task: "t-other".into(),
        run: "run-other".into(),
        commit: "a".repeat(40),
    });
    act(&mut screen, Action::VerifyAgain(None));
    assert!(screen.start_origin.is_none());
}
