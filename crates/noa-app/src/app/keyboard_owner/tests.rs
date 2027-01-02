use std::{iter::repeat, mem::discriminant};

use noa_grid::kitty_clipboard::KittyClipboardRequest;
use noa_ipc::WireId;
use noa_ipc::layout::LayoutApplied;

use super::*;
use crate::split_tree::extract_pane;

const HOST_WINDOW: WindowGroupId = WindowGroupId(1);
const OTHER_WINDOW: WindowGroupId = WindowGroupId(2);

fn tab(id: u64) -> WindowId {
    WindowId::from(id)
}

fn pane(id: u64) -> PaneId {
    PaneId::new(id)
}

fn place(id: u64, group: WindowGroupId) -> TabPlace {
    TabPlace {
        tab: tab(id),
        group,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct FakeTab {
    place: TabPlace,
    root: SplitTree,
}

struct FakeHost<'a> {
    tabs: Vec<FakeTab>,
    open: Vec<OpenAtHost<'a>>,
}

impl<'a> FakeHost<'a> {
    fn new(open: Option<OpenAtHost<'a>>) -> Self {
        let splits = |first, second| {
            SplitTree::split_even(
                SplitOrientation::Horizontal,
                SplitTree::leaf(pane(first)),
                SplitTree::leaf(pane(second)),
            )
        };
        let tab_of = |id, group| FakeTab {
            place: place(id, group),
            root: splits(id * 10, id * 10 + 1),
        };
        Self {
            tabs: vec![
                tab_of(1, HOST_WINDOW),
                tab_of(2, HOST_WINDOW),
                tab_of(3, OTHER_WINDOW),
                tab_of(4, OTHER_WINDOW),
            ],
            open: open.into_iter().collect(),
        }
    }

    fn tab_mut(&mut self, id: u64) -> &mut FakeTab {
        let mut tabs = self.tabs.iter_mut();
        tabs.find(|fake| fake.place.tab == tab(id)).unwrap()
    }

    fn move_pane(&mut self, from: u64, to: u64) -> Result<(), IpcError> {
        move_sessions(self, &[tab(from), tab(to)], |host| {
            let moved = pane(from * 10);
            extract_pane(&mut host.tab_mut(from).root, moved);
            let target = host.tab_mut(to);
            target.root = SplitTree::split_even(
                SplitOrientation::Horizontal,
                target.root.clone(),
                SplitTree::leaf(moved),
            );
            Ok(())
        })
    }

    fn move_tab_to_new_window(&mut self, id: u64) -> Result<(), IpcError> {
        move_sessions(self, &[tab(id)], |host| {
            host.tab_mut(id).place.group = WindowGroupId(9);
            Ok(())
        })
    }
}

impl KeyboardHost for FakeHost<'_> {
    fn open_at_host(&self) -> Vec<OpenAtHost<'_>> {
        self.open.clone()
    }

    fn place_of(&self, tab: WindowId) -> Option<TabPlace> {
        let mut places = self.tabs.iter().map(|fake| fake.place);
        places.find(|place| place.tab == tab)
    }
}

type Move = fn(&mut FakeHost<'_>) -> Result<(), IpcError>;

fn assert_refused(name: &str, open: OpenAtHost<'_>, moves: &[(&str, Move)]) {
    for (what, carry_out) in moves {
        let mut host = FakeHost::new(Some(open));
        let before = host.tabs.clone();
        let refused = carry_out(&mut host);
        assert!(
            matches!(refused, Err(IpcError::HostBusy)),
            "{name}: {what} was {refused:?}"
        );
        assert_eq!(host.tabs, before, "{name}: {what} changed something");
    }
}

fn assert_carried_out(name: &str, open: Option<OpenAtHost<'_>>, moves: &[(&str, Move)]) {
    for (what, carry_out) in moves {
        let mut host = FakeHost::new(open);
        let before = host.tabs.clone();
        let carried_out = carry_out(&mut host);
        assert!(
            carried_out.is_ok(),
            "{name}: {what} was not carried out: {carried_out:?}"
        );
        assert_ne!(host.tabs, before, "{name}: {what} changed nothing");
    }
}

const TOUCHING_TAB_1: [(&str, Move); 4] = [
    ("a pane out of it", |host| host.move_pane(1, 3)),
    ("a pane into it", |host| host.move_pane(3, 1)),
    ("a pane within it", |host| host.move_pane(1, 1)),
    ("it to a new window", |host| host.move_tab_to_new_window(1)),
];
const TOUCHING_TAB_2_BESIDE_IT: [(&str, Move); 3] = [
    ("a pane out of its neighbour", |host| host.move_pane(2, 3)),
    ("a pane into its neighbour", |host| host.move_pane(3, 2)),
    ("its neighbour to a new window", |host| {
        host.move_tab_to_new_window(2)
    }),
];
const IN_THE_OTHER_WINDOW: [(&str, Move); 2] = [
    ("a pane elsewhere", |host| host.move_pane(3, 4)),
    ("a tab elsewhere", |host| host.move_tab_to_new_window(3)),
];

fn kitty_request(osc: &[u8]) -> KittyClipboardRequest {
    let mut terminal = noa_grid::Terminal::new(GridSize::new(8, 2));
    noa_vt::Stream::new().feed(osc, &mut terminal);
    terminal.take_pending_kitty_clipboard().remove(0)
}

fn questions_about_tab_1() -> Vec<(&'static str, ConfirmAction)> {
    let window_id = tab(1);
    let pane_id = pane(10);
    let endpoint = || crate::remote_attach::RemoteEndpoint::parse("127.0.0.1:1234").unwrap();
    let KittyClipboardRequest::Read(read) =
        kitty_request(b"\x1b]5522;type=read;dGV4dC9wbGFpbg==\x1b\\")
    else {
        panic!("a read was asked for");
    };
    let KittyClipboardRequest::Write(write) = kitty_request(
        b"\x1b]5522;type=write\x1b\\\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;aGk=\x1b\\\x1b]5522;type=wdata\x1b\\",
    ) else {
        panic!("a write was asked for");
    };
    vec![
        (
            "attach a remote pane",
            ConfirmAction::AttachRemote {
                window_id,
                endpoint: endpoint(),
            },
        ),
        (
            "retry a remote pane",
            ConfirmAction::RetryDetachedRemote {
                window_id,
                pane_id,
                endpoint: endpoint(),
            },
        ),
        (
            "take a remote pane over",
            ConfirmAction::TakeOverRemote { window_id, pane_id },
        ),
        (
            "paste",
            ConfirmAction::Paste {
                window_id,
                pane_id,
                text: "ls\n".to_string(),
                then_enter: false,
            },
        ),
        (
            "read the clipboard",
            ConfirmAction::ClipboardRead {
                window_id,
                pane_id,
                target: "c".to_string(),
            },
        ),
        (
            "read the clipboard by type",
            ConfirmAction::KittyClipboardRead {
                window_id,
                pane_id,
                read,
                listing: Vec::new(),
                data: Vec::new(),
            },
        ),
        (
            "write the clipboard by type",
            ConfirmAction::KittyClipboardWrite {
                window_id,
                pane_id,
                write,
            },
        ),
        (
            "close the pane",
            ConfirmAction::ClosePane { window_id, pane_id },
        ),
        ("close the tab", ConfirmAction::CloseTab { window_id }),
    ]
}

fn review(review: Review) -> [(&'static str, ConfirmAction); 2] {
    let tabs = vec![tab(1), tab(2)];
    [
        (
            "review the windows",
            ConfirmAction::ReviewWindows { review, tabs },
        ),
        (
            "review a tab",
            ConfirmAction::ReviewTab {
                review,
                tab: tab(1),
                rest: vec![tab(2)],
                accepted: Vec::new(),
            },
        ),
    ]
}

fn questions_about_the_window() -> Vec<(&'static str, ConfirmAction)> {
    let group = HOST_WINDOW;
    let mut questions = vec![("close the window", ConfirmAction::CloseWindow { group })];
    questions.extend(review(Review::CloseWindow { group }));
    questions
}

fn questions_about_everything() -> Vec<(&'static str, ConfirmAction)> {
    let mut questions = vec![("quit", ConfirmAction::Quit)];
    questions.extend(review(Review::Quit));
    questions
}

fn question(action: &ConfirmAction, shown_in: u64) -> OpenAtHost<'_> {
    OpenAtHost {
        owner: KeyboardOwner::Question(action),
        shown_in: tab(shown_in),
    }
}

#[test]
fn a_move_is_carried_out_while_a_pane_has_the_keyboard() {
    assert_carried_out("a pane", None, &TOUCHING_TAB_1);
    assert_carried_out("a pane", None, &TOUCHING_TAB_2_BESIDE_IT);
}

#[test]
fn whatever_is_open_in_a_tab_refuses_a_move_from_or_into_it_and_no_other() {
    let card = App::session_card_id(tab(1), pane(10));
    let clipboard_write = ConfirmAction::ClipboardWrite {
        text: "hi".to_string(),
    };
    let owners = [
        ("a question", KeyboardOwner::Question(&clipboard_write)),
        ("the remote devices", KeyboardOwner::RemoteUi),
        ("the send picker", KeyboardOwner::SendSelectionPicker(&[])),
        ("a tab title", KeyboardOwner::TabTitlePrompt),
        ("a search", KeyboardOwner::SearchPrompt),
        ("the palette", KeyboardOwner::CommandPalette),
        ("the settings", KeyboardOwner::ThemeSettings),
        ("the process monitor", KeyboardOwner::ProcessMonitor),
        ("a card's name", KeyboardOwner::SidebarRename(card)),
        ("a card's menu", KeyboardOwner::SidebarMenu(card)),
        ("copy mode", KeyboardOwner::CopyMode),
        ("a context menu", KeyboardOwner::ContextMenu),
        ("the overview", KeyboardOwner::Overview),
        ("an IME composition", KeyboardOwner::Composition),
    ];
    for (name, owner) in owners {
        let open = OpenAtHost {
            owner,
            shown_in: tab(1),
        };
        assert_refused(name, open, &TOUCHING_TAB_1);
        assert_carried_out(name, Some(open), &TOUCHING_TAB_2_BESIDE_IT);
        assert_carried_out(name, Some(open), &IN_THE_OTHER_WINDOW);
    }
}

#[test]
fn a_question_refuses_a_move_in_the_tab_it_is_about_wherever_it_is_shown() {
    for (name, action) in questions_about_tab_1() {
        for shown_in in [1, 2] {
            assert_refused(name, question(&action, shown_in), &TOUCHING_TAB_1);
        }
        let open = Some(question(&action, 1));
        assert_carried_out(name, open, &TOUCHING_TAB_2_BESIDE_IT);
        assert_carried_out(name, open, &IN_THE_OTHER_WINDOW);
    }
}

#[test]
fn a_question_about_a_window_refuses_a_move_in_each_of_its_tabs() {
    for (name, action) in questions_about_the_window() {
        let open = question(&action, 1);
        assert_refused(name, open, &TOUCHING_TAB_1);
        assert_refused(name, open, &TOUCHING_TAB_2_BESIDE_IT);
        assert_carried_out(name, Some(open), &IN_THE_OTHER_WINDOW);
    }
}

#[test]
fn a_question_about_quitting_refuses_every_move() {
    for (name, action) in questions_about_everything() {
        let open = question(&action, 1);
        assert_refused(name, open, &TOUCHING_TAB_1);
        assert_refused(name, open, &TOUCHING_TAB_2_BESIDE_IT);
        assert_refused(name, open, &IN_THE_OTHER_WINDOW);
    }
}

#[test]
fn what_names_a_pane_of_another_tab_refuses_a_move_there_too() {
    let card = App::session_card_id(tab(1), pane(10));
    let targets = [SendSelectionTarget {
        window_id: tab(1),
        pane_id: pane(10),
        label: "shell".to_string(),
    }];
    for (name, owner) in [
        (
            "the send picker",
            KeyboardOwner::SendSelectionPicker(&targets),
        ),
        ("a card's name", KeyboardOwner::SidebarRename(card)),
        ("a card's menu", KeyboardOwner::SidebarMenu(card)),
    ] {
        let shown_in = tab(2);
        let open = OpenAtHost { owner, shown_in };
        assert_refused(name, open, &TOUCHING_TAB_1);
        assert_refused(name, open, &TOUCHING_TAB_2_BESIDE_IT);
        assert_carried_out(name, Some(open), &IN_THE_OTHER_WINDOW);
    }
}

fn close_questions() -> Vec<(&'static str, ConfirmAction)> {
    questions_about_tab_1()
        .into_iter()
        .filter(|(name, _)| name.starts_with("close"))
        .chain(questions_about_the_window())
        .chain(questions_about_everything())
        .collect()
}

fn asked(action: ConfirmAction) -> Option<ConfirmDialogSession> {
    Some(ConfirmDialogSession {
        window_id: tab(1),
        message: "Close it?".to_string(),
        hint: "Enter: confirm    Esc: cancel".to_string(),
        action,
        armed_at: None,
    })
}

fn carried_out_changes() -> [Result<IpcActionReply, IpcError>; 2] {
    let revision = 8;
    [None, Some(WireId(5))].map(|pane_id| {
        Ok(IpcActionReply::LayoutApplied(LayoutApplied {
            pane_id,
            revision,
        }))
    })
}

#[test]
fn a_carried_out_layout_change_takes_each_close_question_away() {
    assert_eq!(close_questions().len(), 8);
    for change in carried_out_changes() {
        for (name, action) in close_questions() {
            let mut dialog = asked(action);
            let withdrawn = withdraw_close_question(&mut dialog, &change);
            assert!(dialog.is_none(), "{name}");
            assert_eq!(withdrawn.unwrap().window_id, tab(1), "{name}");
            assert!(withdraw_close_question(&mut dialog, &change).is_none());
        }
    }
}

#[test]
fn a_question_stays_unless_it_would_close_what_was_changed_from_afar() {
    let unchanged = [
        Err(IpcError::HostBusy),
        Err(IpcError::StaleRevision { current: 7 }),
        Err(IpcError::Internal("failed to spawn tab".to_string())),
        Ok(IpcActionReply::Ok),
        Ok(IpcActionReply::NewPane(5)),
    ];
    let mut others = questions_about_tab_1();
    others.retain(|(name, _)| !name.starts_with("close"));
    let text = String::new();
    others.push(("write a clipboard", ConfirmAction::ClipboardWrite { text }));
    let close_questions = close_questions().into_iter().zip(repeat(&unchanged[..]));
    let changes = carried_out_changes();
    let others = others.into_iter().zip(repeat(&changes[..]));
    for ((name, action), replies) in close_questions.chain(others) {
        let asked_about = discriminant(&action);
        let mut dialog = asked(action);
        for reply in replies {
            assert!(withdraw_close_question(&mut dialog, reply).is_none());
        }
        let session = dialog.unwrap();
        assert_eq!(discriminant(&session.action), asked_about, "{name}");
        assert_eq!(session.message, "Close it?", "{name}");
    }
}

fn typed(text: &str) -> Key {
    Key::Character(text.into())
}

#[test]
fn a_close_question_takes_the_keys_it_always_took() {
    let answers = [
        (Key::Named(NamedKey::Enter), Some((true, false))),
        (typed("y"), Some((true, false))),
        (Key::Named(NamedKey::Escape), Some((false, false))),
        (typed("N"), Some((false, false))),
        (typed("a"), None),
        (typed("x"), None),
        (Key::Named(NamedKey::Shift), None),
    ];
    for (name, action) in close_questions() {
        for (key, answer) in &answers {
            assert_eq!(action.answer_to(key), *answer, "{name}: {key:?}");
        }
    }
}
