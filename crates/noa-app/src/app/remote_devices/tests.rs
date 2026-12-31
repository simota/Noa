use std::fs;
use std::sync::mpsc::Receiver;

use noa_config::{RemoteHub, RemoteName};
use noa_remote::device::PublicKey;
use noa_remote::trust::Access;

use super::*;
use crate::macos_overlay::{PaletteCardLayout, PaneRectPt};

const DEADLINE: Duration = Duration::from_secs(120);
const COLUMNS: usize = 50;
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g";
const OTHER_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIzn5xo5TsdRcSIzwXFsC4M8HMM8jcvBOkp06kaTHpZO";
/// Printed by `ssh-keygen -lf` for `KEY` and `OTHER_KEY`.
const FINGERPRINT: &str = "SHA256:mKqU+0K8OhKmA8bBQi9Rz0Q5l7/g160hIP+rJYSTNj4";
const OTHER_FINGERPRINT: &str = "SHA256:AT3U6F37IodF3pJaQqaoawaFWtfaRL5NkVzR+Yif0sM";

const UP: Key = Key::Named(NamedKey::ArrowUp);
const DOWN: Key = Key::Named(NamedKey::ArrowDown);
const RETURN: Key = Key::Named(NamedKey::Enter);
const ESCAPE: Key = Key::Named(NamedKey::Escape);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let name = format!("noa-remote-devices-{:016x}", rand::random::<u64>());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn device(name: &str) -> DeviceName {
    name.parse().unwrap()
}

fn this() -> ThisDevice {
    ThisDevice {
        name: Some(device("home-mini")),
        state: "Online".to_owned(),
    }
}

struct Screen {
    devices: RemoteDevices,
    now_ms: u64,
    temp: TempDir,
}

impl Screen {
    fn over(prepare: impl FnOnce(&TrustStore)) -> Self {
        let temp = TempDir::new();
        let store = TrustStore::new(&temp.0);
        prepare(&store);
        let mut devices = RemoteDevices::open(this(), None, Arc::new(|_| true));
        devices.store = Some(store);
        devices.reload();
        Self {
            devices,
            now_ms: unix_now_ms(),
            temp,
        }
    }

    fn store(&self) -> TrustStore {
        TrustStore::new(&self.temp.0)
    }

    fn texts(&self) -> Vec<String> {
        let rows = self.devices.rows(COLUMNS, self.now_ms);
        rows.into_iter().map(|row| row.text).collect()
    }

    fn shows(&self, text: &str) -> bool {
        self.texts().join(" ").contains(text)
    }

    fn selected_row(&self) -> usize {
        let rows = self.devices.rows(COLUMNS, self.now_ms);
        self.devices.selected(&rows)
    }

    fn selected(&self) -> String {
        let shown = self.devices.snapshot(COLUMNS, self.now_ms, None);
        match &shown.rows[shown.selected] {
            PaletteRow::Entry { title, .. } => title.clone(),
            PaletteRow::Header { label } => panic!("the heading {label} is selected"),
        }
    }

    fn press(&mut self, key: &Key) -> Pressed {
        self.devices.press(key, false, COLUMNS, self.now_ms)
    }

    fn moves_to(&mut self, text: &str) {
        while self.selected() != text {
            let before = self.selected_row();
            self.press(&DOWN);
            assert_ne!(self.selected_row(), before, "{text} is not below");
        }
    }

    fn copied(&self, columns: usize) -> Option<String> {
        let fingerprint = self.devices.fingerprint_to_copy(columns, self.now_ms);
        fingerprint.map(|fingerprint| fingerprint.to_string())
    }

    fn in_sight(&self, columns: usize, visible: Visible) -> (Vec<String>, String) {
        let mut shown = self.devices.snapshot(columns, self.now_ms, None);
        let lines = visible(&shown).len();
        self.devices
            .keep_the_notice_in_sight(columns, lines, &mut shown);
        let text = |row: &PaletteRow| match row {
            PaletteRow::Entry { title, .. } => title.clone(),
            PaletteRow::Header { label } => label.clone(),
        };
        let range = visible(&shown);
        assert_eq!(range.len(), lines);
        assert!(range.contains(&shown.selected));
        (
            shown.rows[range].iter().map(text).collect(),
            text(&shown.rows[shown.selected]),
        )
    }

    fn approved(&self, role: Role) -> Vec<String> {
        let listing = self.store().list().unwrap();
        approved(&listing, role)
            .iter()
            .map(|device| format!("{} {}", device.name, device.key.fingerprint()))
            .collect()
    }
}

type Visible = fn(&CommandPaletteSnapshot) -> std::ops::Range<usize>;

fn native_card(height: f64, shown: &CommandPaletteSnapshot) -> std::ops::Range<usize> {
    let pane = PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 1200.0,
        h: height,
    };
    let card = PaletteCardLayout::new(pane, shown);
    card.offset..card.offset + card.shown
}

fn grid_card(rows: u16, shown: &CommandPaletteSnapshot) -> std::ops::Range<usize> {
    let card = noa_render::command_palette_layout(shown, 80, rows).unwrap();
    card.offset..card.offset + card.shown
}

const CARDS: [Visible; 4] = [
    |shown| native_card(900.0, shown),
    |shown| native_card(320.0, shown),
    |shown| grid_card(40, shown),
    |shown| grid_card(9, shown),
];

fn asks(store: &TrustStore, role: Role, name: &str, key: &str) {
    let access = store
        .request(role, &device(name), &key.parse().unwrap())
        .unwrap();
    assert_ne!(access, Access::Approved);
}

fn approves(store: &TrustStore, role: Role, name: &str, key: &str) {
    asks(store, role, name, key);
    let fingerprint = key.parse::<PublicKey>().unwrap().fingerprint();
    store.approve(role, &device(name), &fingerprint).unwrap();
}

fn revokes(store: &TrustStore, role: Role, name: &str, key: &str) {
    let fingerprint = key.parse::<PublicKey>().unwrap().fingerprint();
    store.revoke(role, &device(name), &fingerprint).unwrap();
}

#[test]
fn the_list_shows_this_device_the_requests_and_both_kinds_of_approved_devices() {
    let mut screen = Screen::over(|store| {
        approves(store, Role::Viewer, "laptop", KEY);
        approves(store, Role::Host, "studio", OTHER_KEY);
        asks(store, Role::Viewer, "office", OTHER_KEY);
    });
    screen.devices.key = Some(Ok(FINGERPRINT.parse().unwrap()));
    let asked_at = screen.store().list().unwrap().pending[0].requested_at_unix_ms;
    screen.now_ms = asked_at + 3 * 60 * 1000;
    assert_eq!(
        screen.texts(),
        [
            "This device",
            "home-mini",
            "Online",
            FINGERPRINT,
            "Waiting for approval",
            "office \u{b7} viewer \u{b7} asked 3m ago",
            OTHER_FINGERPRINT,
            "Approved viewers",
            "laptop",
            FINGERPRINT,
            "Approved hosts",
            "studio",
            OTHER_FINGERPRINT,
        ]
    );
}

#[test]
fn an_empty_store_says_none_in_each_section() {
    let screen = Screen::over(|_| {});
    let none = screen.texts().iter().filter(|text| *text == "None").count();
    assert_eq!(none, 3);
    assert_eq!(fs::read_dir(&screen.temp.0).unwrap().count(), 0);
}

#[test]
fn return_alone_never_approves() {
    let mut screen = Screen::over(|store| asks(store, Role::Viewer, "office", KEY));
    screen.moves_to(FINGERPRINT);
    screen.press(&RETURN);
    assert_eq!(screen.selected(), "Not now");
    assert!(screen.shows(FINGERPRINT));
    for _ in 0..5 {
        screen.press(&RETURN);
        screen.devices.press(&RETURN, true, COLUMNS, screen.now_ms);
        assert_eq!(screen.approved(Role::Viewer), [""; 0]);
    }
    assert_eq!(screen.store().list().unwrap().pending.len(), 1);
}

#[test]
fn a_held_return_does_not_answer() {
    let mut screen = Screen::over(|store| asks(store, Role::Viewer, "office", KEY));
    screen.moves_to(FINGERPRINT);
    screen.press(&RETURN);
    screen.moves_to("Approve the viewer office");
    screen.devices.press(&RETURN, true, COLUMNS, screen.now_ms);
    assert_eq!(screen.approved(Role::Viewer), [""; 0]);
    assert_eq!(screen.selected(), "Approve the viewer office");
}

#[test]
fn typed_text_does_nothing() {
    let mut screen = Screen::over(|store| asks(store, Role::Viewer, "office", KEY));
    screen.moves_to(FINGERPRINT);
    screen.press(&RETURN);
    screen.moves_to("Approve the viewer office");
    for key in ["y", "a", " ", "\r"] {
        screen.press(&Key::Character(key.into()));
    }
    screen.press(&Key::Named(NamedKey::Space));
    assert_eq!(screen.selected(), "Approve the viewer office");
    assert_eq!(screen.approved(Role::Viewer), [""; 0]);
}

#[test]
fn a_request_of_each_role_is_approved_by_choosing_it_and_then_the_answer() {
    for (role, word) in [(Role::Viewer, "viewer"), (Role::Host, "host")] {
        let mut screen = Screen::over(|store| asks(store, role, "office", KEY));
        screen.moves_to(FINGERPRINT);
        screen.press(&RETURN);
        screen.press(&DOWN);
        assert_eq!(screen.selected(), format!("Approve the {word} office"));
        screen.press(&RETURN);
        assert_eq!(screen.approved(role), [format!("office {FINGERPRINT}")]);
        assert!(screen.shows(&format!("The {word} office is approved.")));
        assert_eq!(screen.selected(), FINGERPRINT);
    }
}

#[test]
fn a_changed_key_is_shown_beside_the_old_one_with_a_warning() {
    let mut screen = Screen::over(|store| {
        approves(store, Role::Viewer, "office", KEY);
        asks(store, Role::Viewer, "office", OTHER_KEY);
    });
    let warning = [
        "Warning: its key changed. Approved before:",
        FINGERPRINT,
        "It asks now with another key:",
        OTHER_FINGERPRINT,
    ];
    let has_warning = |screen: &Screen| {
        let texts = screen.texts();
        texts.windows(warning.len()).any(|rows| rows == warning)
    };
    assert!(has_warning(&screen));
    screen.moves_to(OTHER_FINGERPRINT);
    screen.press(&RETURN);
    assert!(has_warning(&screen));
    assert_eq!(screen.selected(), "Not now");
}

fn screen_about_to_approve() -> Screen {
    let mut screen = Screen::over(|store| asks(store, Role::Viewer, "office", KEY));
    screen.moves_to(FINGERPRINT);
    screen.press(&RETURN);
    screen.press(&DOWN);
    assert_eq!(screen.selected(), "Approve the viewer office");
    screen
}

#[test]
fn a_request_that_changed_before_the_answer_is_not_approved() {
    let mut screen = screen_about_to_approve();
    asks(&screen.store(), Role::Viewer, "office", OTHER_KEY);
    screen.press(&RETURN);
    assert_eq!(screen.approved(Role::Viewer), [""; 0]);
    assert!(screen.shows("Nothing is approved: the viewer office"));
    assert!(screen.shows("asks with another key"));
    assert_eq!(screen.selected(), OTHER_FINGERPRINT);
}

#[test]
fn a_change_that_the_screen_sees_first_takes_the_question_back() {
    let mut screen = screen_about_to_approve();
    asks(&screen.store(), Role::Viewer, "office", OTHER_KEY);
    screen.devices.reload();
    assert!(screen.shows("Nothing is approved: the viewer office changed"));
    assert_eq!(screen.selected(), OTHER_FINGERPRINT);
    screen.press(&RETURN);
    assert_eq!(screen.approved(Role::Viewer), [""; 0]);
    assert_eq!(screen.selected(), "Not now");
    assert!(screen.shows(OTHER_FINGERPRINT));
}

#[test]
fn a_request_that_is_gone_is_not_approved() {
    for sees_it_first in [false, true] {
        let mut screen = screen_about_to_approve();
        let office = device("office");
        screen.store().dismiss(Role::Viewer, &office).unwrap();
        if sees_it_first {
            screen.devices.reload();
        }
        screen.press(&RETURN);
        assert!(screen.shows("Nothing is approved"));
        assert_eq!(screen.selected(), "home-mini");
        assert_eq!(screen.approved(Role::Viewer), [""; 0]);
    }
}

#[test]
fn a_question_stays_as_it_is_while_other_entries_change() {
    let mut screen = screen_about_to_approve();
    asks(&screen.store(), Role::Viewer, "laptop", OTHER_KEY);
    screen.devices.reload();
    assert_eq!(screen.selected(), "Approve the viewer office");
    assert!(!screen.shows("laptop"));
    screen.press(&RETURN);
    let office = format!("office {FINGERPRINT}");
    assert_eq!(screen.approved(Role::Viewer), [office]);
}

#[test]
fn an_approved_device_is_revoked_only_by_the_second_answer() {
    for (role, word) in [(Role::Viewer, "viewer"), (Role::Host, "host")] {
        let mut screen = Screen::over(|store| approves(store, role, "office", KEY));
        screen.moves_to("office");
        screen.press(&RETURN);
        assert_eq!(screen.selected(), "Not now");
        assert!(screen.shows(FINGERPRINT));
        screen.press(&RETURN);
        assert_eq!(screen.approved(role).len(), 1);
        assert_eq!(screen.selected(), FINGERPRINT);
        screen.press(&RETURN);
        screen.press(&DOWN);
        assert_eq!(screen.selected(), format!("Revoke the {word} office"));
        screen.press(&RETURN);
        assert_eq!(screen.approved(role), [""; 0]);
        assert!(screen.shows(&format!("The {word} office is revoked.")));
        assert_eq!(screen.selected(), "home-mini");
    }
}

fn screen_about_to_revoke(role: Role) -> Screen {
    let mut screen = Screen::over(|store| approves(store, role, "office", KEY));
    screen.moves_to("office");
    screen.press(&RETURN);
    screen.press(&DOWN);
    assert_eq!(screen.selected(), format!("Revoke the {role} office"));
    screen
}

#[test]
fn a_revocation_of_a_key_that_was_replaced_asks_again_with_the_new_one() {
    for role in [Role::Viewer, Role::Host] {
        for sees_it_first in [false, true] {
            let mut screen = screen_about_to_revoke(role);
            approves(&screen.store(), role, "office", OTHER_KEY);
            if sees_it_first {
                screen.devices.reload();
            } else {
                screen.press(&RETURN);
            }
            let new_key = format!("office {OTHER_FINGERPRINT}");
            assert_eq!(screen.approved(role), [new_key]);
            assert!(screen.shows("Nothing is revoked: "));
            assert!(screen.shows(&format!("The {role} office is approved with this key:")));
            assert!(screen.shows(OTHER_FINGERPRINT));
            assert!(!screen.shows(FINGERPRINT));
            assert_eq!(screen.selected(), "Not now");
            screen.press(&DOWN);
            assert_eq!(screen.selected(), format!("Revoke the {role} office"));
            screen.press(&RETURN);
            assert_eq!(screen.approved(role), [""; 0]);
        }
    }
}

#[test]
fn a_revocation_that_fails_or_comes_too_late_goes_back_to_the_list() {
    let mut failed = screen_about_to_revoke(Role::Viewer);
    fs::create_dir(failed.temp.0.join("trust.json.new")).unwrap();
    failed.press(&RETURN);
    assert!(failed.shows("Nothing is revoked: "));
    assert_eq!(failed.devices.question, None);
    assert_eq!(failed.selected(), FINGERPRINT);
    assert_eq!(failed.approved(Role::Viewer).len(), 1);

    for sees_it_first in [false, true] {
        let mut late = screen_about_to_revoke(Role::Viewer);
        revokes(&late.store(), Role::Viewer, "office", KEY);
        if sees_it_first {
            late.devices.reload();
        } else {
            late.press(&RETURN);
        }
        assert!(late.shows("Nothing is revoked: "));
        assert_eq!(late.devices.question, None);
        assert_eq!(late.selected(), "home-mini");
    }
}

#[test]
fn a_refresh_keeps_the_selection_on_its_entry() {
    let mut screen = Screen::over(|store| {
        asks(store, Role::Viewer, "office", KEY);
        approves(store, Role::Viewer, "laptop", KEY);
        approves(store, Role::Viewer, "studio", KEY);
    });
    let store = screen.store();
    screen.moves_to("studio");
    asks(&store, Role::Viewer, "tablet", OTHER_KEY);
    revokes(&store, Role::Viewer, "laptop", KEY);
    screen.devices.reload();
    assert_eq!(screen.selected(), "studio");
    assert!(screen.shows("tablet"));
}

#[test]
fn a_selected_entry_that_goes_away_does_not_hand_the_selection_to_the_next_one() {
    let mut screen = Screen::over(|store| {
        asks(store, Role::Viewer, "office", KEY);
        asks(store, Role::Viewer, "tablet", OTHER_KEY);
    });
    screen.moves_to(FINGERPRINT);
    let office = device("office");
    screen.store().dismiss(Role::Viewer, &office).unwrap();
    screen.devices.reload();
    assert_eq!(screen.selected(), "home-mini");
    screen.press(&RETURN);
    assert_eq!(screen.devices.question, None);
}

#[test]
fn a_damaged_store_says_that_nothing_is_approved() {
    let mut screen = Screen::over(|store| approves(store, Role::Viewer, "office", KEY));
    fs::write(screen.temp.0.join("trust.json"), "{").unwrap();
    screen.devices.reload();
    assert!(screen.shows("Nothing is approved: the approvals cannot be"));
    assert!(screen.texts().join(" ").contains("is damaged"));
    assert!(!screen.shows("office"));
    for _ in 0..screen.texts().len() {
        screen.press(&DOWN);
        screen.press(&RETURN);
        assert_eq!(screen.devices.question, None);
    }

    let mut asked = screen_about_to_approve();
    fs::write(asked.temp.0.join("trust.json"), "{").unwrap();
    asked.press(&RETURN);
    assert!(asked.shows("Nothing is approved: "));
    assert!(asked.shows("the approvals cannot be"));
}

#[test]
fn an_error_of_the_store_is_shown_whole() {
    let mut screen = screen_about_to_approve();
    let staging = screen.temp.0.join("trust.json.new");
    fs::create_dir(&staging).unwrap();
    screen.press(&RETURN);
    let shown = screen.texts().join("");
    assert!(shown.contains("Nothing is approved:"), "{shown}");
    assert!(shown.contains("cannot remove"), "{shown}");
    assert_eq!(screen.approved(Role::Viewer), [""; 0]);
    assert_eq!(screen.selected(), FINGERPRINT);
}

#[test]
fn escape_goes_back_from_a_question_and_then_closes() {
    let mut screen = screen_about_to_approve();
    assert_eq!(screen.press(&ESCAPE), Pressed::Stay);
    assert_eq!(screen.selected(), FINGERPRINT);
    assert_eq!(screen.approved(Role::Viewer), [""; 0]);
    assert_eq!(screen.press(&ESCAPE), Pressed::Close);
}

#[test]
fn the_arrows_reach_every_line_but_the_headings() {
    let mut screen = Screen::over(|store| asks(store, Role::Viewer, "office", KEY));
    let lines: Vec<String> = screen
        .devices
        .rows(COLUMNS, screen.now_ms)
        .into_iter()
        .filter(|row| row.entry.is_some())
        .map(|row| row.text)
        .collect();
    let mut down = vec![screen.selected()];
    for _ in 1..lines.len() {
        screen.press(&DOWN);
        down.push(screen.selected());
    }
    assert_eq!(down, lines);
    screen.press(&DOWN);
    assert_eq!(screen.selected(), lines[lines.len() - 1]);
    for line in lines.iter().rev().skip(1) {
        screen.press(&UP);
        assert_eq!(screen.selected(), *line);
    }
    screen.press(&UP);
    assert_eq!(screen.selected(), lines[0]);
}

#[test]
fn a_narrow_pane_shows_a_fingerprint_whole_on_more_lines() {
    let screen = Screen::over(|store| asks(store, Role::Viewer, "office", KEY));
    for columns in [1, 23, 49, 50, 200] {
        let rows = screen.devices.rows(columns, screen.now_ms);
        assert!(
            rows.iter()
                .all(|row| { row.entry.is_none() || row.text.chars().count() <= columns })
        );
        let request = Entry::Request(Role::Viewer, device("office"));
        let text: String = rows
            .into_iter()
            .filter(|row| row.entry.as_ref() == Some(&request))
            .map(|row| row.text)
            .collect();
        assert!(text.ends_with(FINGERPRINT), "{columns}: {text}");
    }
}

#[test]
fn text_from_outside_is_wrapped_without_control_characters() {
    assert_eq!(wrapped("a\x1b[31m b\nc", 50), ["a[31m b c"]);
    assert_eq!(wrapped("one two three", 7), ["one two", "three"]);
    assert_eq!(wrapped("a abcdef", 4), ["a", "abcd", "ef"]);
    assert_eq!(wrapped("", 4), [""]);
}

#[test]
fn the_fingerprint_of_what_is_selected_is_copied() {
    let mut screen = Screen::over(|store| {
        approves(store, Role::Viewer, "laptop", KEY);
        asks(store, Role::Viewer, "office", OTHER_KEY);
    });
    let copied = |screen: &Screen| {
        let fingerprint = screen.devices.fingerprint_to_copy(COLUMNS, screen.now_ms);
        fingerprint.map(|fingerprint| fingerprint.to_string())
    };
    assert_eq!(copied(&screen), None);
    screen.devices.key = Some(Ok(FINGERPRINT.parse().unwrap()));
    assert_eq!(copied(&screen).as_deref(), Some(FINGERPRINT));
    screen.moves_to(OTHER_FINGERPRINT);
    assert_eq!(copied(&screen).as_deref(), Some(OTHER_FINGERPRINT));
    screen.press(&RETURN);
    assert_eq!(screen.selected(), "Not now");
    assert_eq!(copied(&screen).as_deref(), Some(OTHER_FINGERPRINT));
    screen.press(&ESCAPE);
    screen.moves_to("laptop");
    assert_eq!(copied(&screen).as_deref(), Some(FINGERPRINT));
}

#[test]
fn each_fingerprint_of_a_changed_key_is_copied_from_its_own_lines() {
    let mut screen = Screen::over(|store| {
        approves(store, Role::Viewer, "office", KEY);
        asks(store, Role::Viewer, "office", OTHER_KEY);
    });
    for in_question in [false, true] {
        if in_question {
            screen.moves_to(OTHER_FINGERPRINT);
            screen.press(&RETURN);
            assert_eq!(screen.copied(COLUMNS).as_deref(), Some(OTHER_FINGERPRINT));
            while !screen.selected().starts_with("Warning") {
                screen.press(&UP);
            }
        }
        screen.moves_to("Warning: its key changed. Approved before:");
        assert_eq!(screen.copied(COLUMNS).as_deref(), Some(FINGERPRINT));
        screen.moves_to(FINGERPRINT);
        assert_eq!(screen.copied(COLUMNS).as_deref(), Some(FINGERPRINT));
        screen.moves_to("It asks now with another key:");
        assert_eq!(screen.copied(COLUMNS).as_deref(), Some(OTHER_FINGERPRINT));
        screen.moves_to(OTHER_FINGERPRINT);
        assert_eq!(screen.copied(COLUMNS).as_deref(), Some(OTHER_FINGERPRINT));
    }
}

#[test]
fn every_line_of_a_wrapped_fingerprint_copies_the_whole_of_it() {
    let mut screen = Screen::over(|store| {
        approves(store, Role::Viewer, "office", KEY);
        asks(store, Role::Viewer, "office", OTHER_KEY);
    });
    let columns = 23;
    let request = Entry::Request(Role::Viewer, device("office"));
    let rows = screen.devices.rows(columns, screen.now_ms);
    let mut pieces = 0;
    for (at, row) in rows.iter().enumerate() {
        for whole in [FINGERPRINT, OTHER_FINGERPRINT] {
            if row.entry.as_ref() == Some(&request) && whole.contains(&row.text) {
                screen.devices.select(&rows, at);
                assert_eq!(screen.copied(columns).as_deref(), Some(whole));
                pieces += 1;
            }
        }
    }
    assert_eq!(pieces, 6);
}

#[test]
fn a_fingerprint_stays_selected_while_its_request_grows_older() {
    let columns = 30;
    let mut screen = Screen::over(|store| {
        approves(store, Role::Viewer, "office", KEY);
        asks(store, Role::Viewer, "office", OTHER_KEY);
    });
    let asked_at = screen.store().list().unwrap().pending[0].requested_at_unix_ms;
    let ages = [45, 60, 59 * 60, 3600].map(|seconds| asked_at + seconds * 1000);
    for in_question in [false, true] {
        if in_question {
            screen.moves_to(OTHER_FINGERPRINT);
            screen.press(&RETURN);
        }
        let mut lengths = std::collections::BTreeSet::new();
        let mut selected = 0;
        for (before, after) in ages.into_iter().zip(ages.into_iter().skip(1)) {
            let shown = screen.devices.rows(columns, before);
            lengths.insert(shown.len());
            for (at, row) in shown.iter().enumerate() {
                if row.entry.is_none() || row.part == Part::About {
                    continue;
                }
                screen.devices.select(&shown, at);
                let later = screen.devices.rows(columns, after);
                assert_eq!(later[screen.devices.selected(&later)], *row);
                assert_eq!(
                    screen.devices.fingerprint_to_copy(columns, after),
                    row.fingerprint
                );
                selected += usize::from(row.part == Part::OldKey);
            }
        }
        assert_eq!(selected, 6);
        if !in_question {
            assert!(lengths.len() > 1);
        }
        screen.devices.selection = Selection::key_of(Entry::ThisDevice);
    }
}

#[test]
fn a_selected_key_stays_selected_when_another_key_is_approved_before_it() {
    let mut screen = Screen::over(|store| asks(store, Role::Viewer, "office", OTHER_KEY));
    screen.moves_to(OTHER_FINGERPRINT);
    approves(&screen.store(), Role::Viewer, "office", KEY);
    asks(&screen.store(), Role::Viewer, "office", OTHER_KEY);
    screen.devices.reload();
    assert!(screen.shows("Warning: its key changed."));
    assert_eq!(screen.selected(), OTHER_FINGERPRINT);
    assert_eq!(screen.copied(COLUMNS).as_deref(), Some(OTHER_FINGERPRINT));
}

fn office_after(others: &[&str]) -> Screen {
    let mut screen = Screen::over(|store| {
        approves(store, Role::Viewer, "office", OTHER_KEY);
        for name in others {
            asks(store, Role::Viewer, name, OTHER_KEY);
        }
        asks(store, Role::Viewer, "office", KEY);
    });
    screen.moves_to(FINGERPRINT);
    screen.press(&RETURN);
    screen.press(&DOWN);
    screen
}

#[test]
fn a_failed_approval_below_the_first_screenful_shows_its_error_and_the_device() {
    for visible in CARDS {
        let mut screen = office_after(&["laptop", "studio", "tablet"]);
        fs::create_dir(screen.temp.0.join("trust.json.new")).unwrap();
        screen.press(&RETURN);
        assert!(screen.approved(Role::Viewer)[0].ends_with(OTHER_FINGERPRINT));
        let error = wrapped(&screen.devices.notice.as_ref().unwrap().text, COLUMNS);
        let (rows, selected) = screen.in_sight(COLUMNS, visible);
        assert!(rows[0].starts_with("Nothing is approved:"), "{rows:?}");
        let expected = error.len().min(rows.len() - rows.len().div_ceil(4));
        assert_eq!(rows[..expected], error[..expected]);
        assert_eq!(selected, FINGERPRINT);
    }
}

#[test]
fn a_notice_longer_than_the_card_is_read_by_moving_up_into_it() {
    for visible in CARDS {
        let mut screen = office_after(&["laptop", "studio", "tablet"]);
        screen.press(&ESCAPE);
        let words: Vec<String> = (0..40).map(|number| format!("{number:030}")).collect();
        screen.devices.notice = Some(Notice {
            text: words.join(" "),
            holds_while: None,
            is_pinned: true,
        });
        let (rows, selected) = screen.in_sight(COLUMNS, visible);
        assert_eq!(rows[0], words[0]);
        assert_eq!(selected, FINGERPRINT);
        let mut read = std::collections::BTreeSet::new();
        for _ in 0..screen.texts().len() {
            screen.press(&UP);
            read.insert(screen.in_sight(COLUMNS, visible).1);
        }
        assert!(words.iter().all(|word| read.contains(word)));
    }
}

#[test]
fn the_headings_are_read_after_a_notice_in_the_smallest_card() {
    let pane = PaneRectPt {
        x: 0.0,
        y: 0.0,
        w: 300.0,
        h: 200.0,
    };
    let columns = crate::macos_overlay::palette_columns(pane.w);
    let visible: Visible = |shown| native_card(200.0, shown);
    for prepare in [
        |_: &TrustStore| {},
        |store: &TrustStore| {
            asks(store, Role::Viewer, "office", OTHER_KEY);
            approves(store, Role::Viewer, "laptop", KEY);
            approves(store, Role::Host, "studio", KEY);
        },
    ] {
        let mut screen = Screen::over(prepare);
        screen.devices.notice = Some(Notice {
            text: "The fingerprint is on the clipboard.".to_owned(),
            holds_while: None,
            is_pinned: true,
        });
        let (rows, selected) = screen.in_sight(columns, visible);
        assert_eq!(
            rows,
            ["The fingerprint is on", "the clipboard.", "home-mini"]
        );
        assert_eq!(selected, "home-mini");
        let mut read = Vec::new();
        for _ in 0..screen.devices.rows(columns, screen.now_ms).len() {
            screen.devices.press(&DOWN, false, columns, screen.now_ms);
            read.extend(screen.in_sight(columns, visible).0);
        }
        for heading in ["Waiting for approval", "Approved viewers", "Approved hosts"] {
            assert!(read.iter().any(|row| row == heading), "{heading}: {read:?}");
        }
    }
}

#[test]
fn the_word_of_an_approval_goes_when_the_device_is_revoked_elsewhere() {
    for role in [Role::Viewer, Role::Host] {
        let mut screen = Screen::over(|store| asks(store, role, "office", KEY));
        screen.moves_to(FINGERPRINT);
        screen.press(&RETURN);
        screen.press(&DOWN);
        screen.press(&RETURN);
        let word = format!("The {role} office is approved.");
        asks(&screen.store(), role, "laptop", OTHER_KEY);
        screen.devices.reload();
        assert!(screen.shows(&word));
        revokes(&screen.store(), role, "office", KEY);
        screen.devices.reload();
        assert!(!screen.shows(&word));
    }
}

#[test]
fn the_word_of_a_revocation_goes_when_the_device_is_approved_elsewhere() {
    for role in [Role::Viewer, Role::Host] {
        let mut screen = Screen::over(|store| approves(store, role, "office", KEY));
        screen.moves_to("office");
        screen.press(&RETURN);
        screen.press(&DOWN);
        screen.press(&RETURN);
        let word = format!("The {role} office is revoked.");
        screen.devices.reload();
        assert!(screen.shows(&word));
        approves(&screen.store(), role, "office", OTHER_KEY);
        screen.devices.reload();
        assert!(!screen.shows(&word));
        assert!(screen.shows(OTHER_FINGERPRINT));
    }
}

#[test]
fn the_word_that_nothing_is_approved_goes_when_the_device_is_approved_elsewhere() {
    let mut screen = screen_about_to_approve();
    let staging = screen.temp.0.join("trust.json.new");
    fs::create_dir(&staging).unwrap();
    screen.press(&RETURN);
    fs::remove_dir(&staging).unwrap();
    asks(&screen.store(), Role::Viewer, "laptop", OTHER_KEY);
    screen.devices.reload();
    assert!(screen.shows("Nothing is approved:"));
    let fingerprint = FINGERPRINT.parse().unwrap();
    let office = device("office");
    let store = screen.store();
    store.approve(Role::Viewer, &office, &fingerprint).unwrap();
    screen.devices.reload();
    assert!(!screen.shows("Nothing is approved:"));
}

#[test]
fn a_damaged_store_takes_back_the_word_of_an_approval() {
    let mut screen = screen_about_to_approve();
    screen.press(&RETURN);
    assert!(screen.shows("The viewer office is approved."));
    fs::write(screen.temp.0.join("trust.json"), "{").unwrap();
    screen.devices.reload();
    assert!(!screen.shows("is approved."));
    assert!(screen.shows("Nothing is approved: the approvals cannot be"));
}

#[test]
fn only_a_line_that_return_acts_on_is_drawn_as_one() {
    let mut screen = Screen::over(|store| asks(store, Role::Viewer, "office", KEY));
    let runs = |screen: &Screen| {
        let shown = screen.devices.snapshot(COLUMNS, screen.now_ms, None);
        noa_render::command_palette_legend(&shown, usize::MAX).contains("Run")
    };
    assert!(!runs(&screen));
    screen.moves_to(FINGERPRINT);
    assert!(runs(&screen));
    screen.press(&RETURN);
    assert!(runs(&screen));
    screen.press(&UP);
    assert!(!runs(&screen));
}

#[test]
fn every_state_of_this_device_is_named() {
    let state = |host: bool, hub: bool, name: bool, state: HostState| {
        let mut config = AppConfig::from_startup(
            noa_config::StartupConfig::default(),
            false,
            noa_config::ConfigOverrides::default(),
        );
        config.remote_host = host;
        config.remote_hub = hub.then(|| RemoteHub::parse("noa@hub").unwrap());
        config.remote_name = name.then(|| RemoteName::parse("home-mini").unwrap());
        let this = ThisDevice::new(&config, &state);
        assert_eq!(this.name, name.then(|| device("home-mini")));
        this.state
    };
    let waiting = |reason: &str| HostState::Waiting {
        reason: reason.to_owned(),
    };
    for (host, hub, name, needs) in [
        (false, true, true, "remote-host = true"),
        (true, false, true, "a valid remote-hub"),
        (true, true, false, "a valid remote-name"),
        (
            false,
            false,
            false,
            "remote-host = true, a valid remote-hub, a valid remote-name",
        ),
    ] {
        let expected = format!("Off: the config needs {needs}");
        assert_eq!(state(host, hub, name, HostState::Off), expected);
        assert_eq!(
            state(host, hub, name, waiting("remote-host needs")),
            expected
        );
    }
    for (host, text) in [
        (HostState::Off, "Off"),
        (HostState::Connecting, "Connecting to the hub"),
        (HostState::Online, "Online"),
        (
            waiting("the hub did not answer"),
            "Waiting: the hub did not answer",
        ),
    ] {
        assert_eq!(state(true, true, true, host), text);
    }
}

#[test]
fn a_missing_name_and_an_unreadable_key_are_said() {
    let mut screen = Screen::over(|_| {});
    assert!(screen.shows("Reading the fingerprint"));
    screen.devices.this.name = None;
    screen.devices.key = Some(Err("others can read the key".to_owned()));
    assert!(screen.shows("No name is set (remote-name)"));
    assert!(screen.shows("No fingerprint: others can read the key"));
}

fn next(heard: &Receiver<UserEvent>) -> RemoteDevicesEvent {
    match heard.recv_timeout(DEADLINE).unwrap() {
        UserEvent::RemoteDevices(event) => event,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_open_screen_reads_the_key_and_hears_each_change_of_the_store() {
    let temp = TempDir::new();
    let directory = temp.0.join("remote");
    let (sender, heard) = mpsc::channel();
    let sender = Mutex::new(sender);
    let events: EventSink = Arc::new(move |event| sender.lock().send(event).is_ok());
    let devices = RemoteDevices::open(this(), Some(directory.clone()), events);
    let key = DeviceKey::load_or_create(&directory).unwrap();
    let fingerprint = key.public().fingerprint();
    assert_eq!(next(&heard), RemoteDevicesEvent::KeyRead(Ok(fingerprint)));
    assert_eq!(next(&heard), RemoteDevicesEvent::StoreChanged);
    asks(&TrustStore::new(&directory), Role::Viewer, "office", KEY);
    assert_eq!(next(&heard), RemoteDevicesEvent::StoreChanged);
    fs::write(directory.join("trust.json"), "{").unwrap();
    assert_eq!(next(&heard), RemoteDevicesEvent::StoreChanged);

    drop(devices);
    assert_eq!(
        heard.recv_timeout(DEADLINE),
        Err(RecvTimeoutError::Disconnected)
    );
}

#[test]
fn an_attach_remote_that_runs_in_another_tab_is_kept() {
    let (here, elsewhere) = (WindowId::from(1), WindowId::from(2));
    let over = |remote_ui: &RemoteUiSession| {
        Opening::over(here, ActiveOverlay::None, None, Some(remote_ui))
    };
    let running = RemoteUiSession::loading(elsewhere, 7, "Creating remote tab".to_owned());
    assert_eq!(over(&running), Opening::AttachRemoteRuns);

    let devices = RemoteDevices::open(this(), None, Arc::new(|_| true));
    let elsewhere = RemoteUiSession::devices(elsewhere, devices);
    assert_eq!(over(&elsewhere), Opening::Opens);
}

#[test]
fn the_title_prompt_keeps_the_keyboard_of_its_own_tab() {
    let (here, elsewhere) = (WindowId::from(1), WindowId::from(2));
    let over = |overlay, prompt_in: Option<WindowId>| {
        let prompt = prompt_in.map(|window_id| TabTitlePromptSession {
            window_id,
            buffer: String::new(),
        });
        Opening::over(here, overlay, prompt.as_ref(), None)
    };
    assert_eq!(over(ActiveOverlay::None, None), Opening::Opens);
    assert_eq!(
        over(ActiveOverlay::None, Some(here)),
        Opening::KeyboardIsTaken
    );
    assert_eq!(over(ActiveOverlay::None, Some(elsewhere)), Opening::Opens);
    assert_eq!(over(ActiveOverlay::Search, None), Opening::KeyboardIsTaken);
}
