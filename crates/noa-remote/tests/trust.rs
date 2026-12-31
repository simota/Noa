use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use noa_remote::device::{DeviceName, PublicKey};
use noa_remote::trust::{Access, ApprovedDevice, Listing, Role, TrustError, TrustStore};

const ROLES: [Role; 2] = [Role::Viewer, Role::Host];

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("noa-trust-{}-{number}", std::process::id());
            let path = std::env::temp_dir().join(name);
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create {}: {error}", path.display()),
            }
        }
    }

    fn store(&self) -> TrustStore {
        TrustStore::new(&self.0)
    }

    fn file(&self) -> PathBuf {
        self.0.join("trust.json")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.file()).unwrap()
    }

    fn list(&self) -> Listing {
        self.store().list().unwrap()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct SetOnDrop<'a>(&'a AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn name(text: &str) -> DeviceName {
    text.parse().unwrap()
}

fn key(number: usize) -> PublicKey {
    let symbol = |digit: usize| char::from(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"[digit % 26]);
    format!(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}{}{}{}",
        "A".repeat(40),
        symbol(number / 676),
        symbol(number / 26),
        symbol(number)
    )
    .parse()
    .unwrap()
}

fn device(text: &str, number: usize) -> ApprovedDevice {
    ApprovedDevice {
        name: name(text),
        key: key(number),
    }
}

fn approve(store: &TrustStore, role: Role, text: &str, number: usize) {
    let access = store.request(role, &name(text), &key(number)).unwrap();
    assert_ne!(access, Access::Approved);
    store
        .approve(role, &name(text), &key(number).fingerprint())
        .unwrap();
}

fn pending_names(listing: &Listing) -> Vec<String> {
    listing
        .pending
        .iter()
        .map(|entry| entry.name.to_string())
        .collect()
}

fn unix_now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

#[test]
fn an_unknown_device_waits_with_the_time_until_its_fingerprint_is_approved() {
    let directory = Directory::new();
    let store = directory.store();
    let before = unix_now_ms();
    for _ in 0..2 {
        let access = store.request(Role::Viewer, &name("office"), &key(1));
        assert_eq!(access.unwrap(), Access::Pending);
    }
    let after = unix_now_ms();

    let listing = directory.list();
    assert_eq!(listing.viewers, []);
    let [pending] = &listing.pending[..] else {
        panic!("{listing:?}");
    };
    assert_eq!(
        (pending.role, &pending.name),
        (Role::Viewer, &name("office"))
    );
    assert_eq!(
        (&pending.key, &pending.previously_approved),
        (&key(1), &None)
    );
    assert!((before..=after).contains(&u128::from(pending.requested_at_unix_ms)));

    store
        .approve(Role::Viewer, &name("office"), &key(1).fingerprint())
        .unwrap();
    let access = store.request(Role::Viewer, &name("office"), &key(1));
    assert_eq!(access.unwrap(), Access::Approved);
    let listing = directory.list();
    assert_eq!(listing.viewers, [device("office", 1)]);
    assert_eq!(listing.pending, []);
}

#[test]
fn approving_in_one_role_never_grants_the_other() {
    for (granted, other) in [(Role::Viewer, Role::Host), (Role::Host, Role::Viewer)] {
        let directory = Directory::new();
        let store = directory.store();
        let mini = name("mini");
        assert_eq!(
            store.request(other, &mini, &key(1)).unwrap(),
            Access::Pending
        );
        approve(&store, granted, "mini", 1);

        assert_eq!(
            store.request(granted, &mini, &key(1)).unwrap(),
            Access::Approved
        );
        assert_eq!(
            store.request(other, &mini, &key(1)).unwrap(),
            Access::Pending
        );
        let listing = store.list().unwrap();
        let (granted_list, other_list) = match granted {
            Role::Viewer => (&listing.viewers, &listing.hosts),
            Role::Host => (&listing.hosts, &listing.viewers),
        };
        assert_eq!(*granted_list, [device("mini", 1)]);
        assert_eq!(*other_list, []);
        assert_eq!(listing.pending.len(), 1);
        assert_eq!(listing.pending[0].role, other);

        store.dismiss(other, &mini).unwrap();
        assert!(matches!(
            store.revoke(other, &mini, &key(1).fingerprint()),
            Err(TrustError::NotApproved { .. })
        ));
        assert_eq!(
            store.request(granted, &mini, &key(1)).unwrap(),
            Access::Approved
        );
    }
}

#[test]
fn another_key_for_an_approved_name_gets_no_access_and_shows_both_fingerprints() {
    let directory = Directory::new();
    let store = directory.store();
    let office = name("office");
    approve(&store, Role::Viewer, "office", 1);
    let request = |number| store.request(Role::Viewer, &office, &key(number)).unwrap();

    assert_eq!(request(2), Access::KeyChanged);
    assert_eq!(request(2), Access::KeyChanged);
    assert_eq!(request(1), Access::Approved);
    let listing = store.list().unwrap();
    assert_eq!(listing.viewers, [device("office", 1)]);
    let [pending] = &listing.pending[..] else {
        panic!("{listing:?}");
    };
    assert_eq!(pending.key.fingerprint(), key(2).fingerprint());
    assert_eq!(pending.previously_approved, Some(key(1).fingerprint()));

    store
        .approve(Role::Viewer, &office, &key(2).fingerprint())
        .unwrap();
    assert_eq!(request(2), Access::Approved);
    assert_eq!(request(1), Access::KeyChanged);
    assert_eq!(store.list().unwrap().viewers, [device("office", 2)]);
}

#[test]
fn a_key_that_changed_between_display_and_approval_is_not_approved() {
    let directory = Directory::new();
    let noa = directory.store();
    let command = directory.store();
    let office = name("office");
    assert_eq!(
        noa.request(Role::Viewer, &office, &key(1)).unwrap(),
        Access::Pending
    );
    let shown = command.list().unwrap().pending[0].key.fingerprint();
    assert_eq!(
        noa.request(Role::Viewer, &office, &key(2)).unwrap(),
        Access::Pending
    );
    drop(noa);

    let noa = directory.store();
    for store in [&command, &noa] {
        assert!(matches!(
            store.approve(Role::Viewer, &office, &shown),
            Err(TrustError::OtherFingerprint { .. })
        ));
    }
    let listing = directory.list();
    assert_eq!(listing.viewers, []);
    assert_eq!(listing.pending[0].key, key(2));
}

#[test]
fn a_key_change_at_once_refuses_the_old_fingerprint() {
    let directory = Directory::new();
    let store = directory.store();
    let office = name("office");
    for number in [1, 2] {
        let access = store.request(Role::Viewer, &office, &key(number));
        assert_eq!(access.unwrap(), Access::Pending);
    }
    assert!(matches!(
        store.approve(Role::Viewer, &office, &key(1).fingerprint()),
        Err(TrustError::OtherFingerprint { .. })
    ));
    assert_eq!(store.list().unwrap().viewers, []);
}

#[test]
fn a_key_change_in_one_store_refuses_the_old_fingerprint_in_another_open_store() {
    let directory = Directory::new();
    let (noa, command) = (directory.store(), directory.store());
    let office = name("office");
    let request = |number| noa.request(Role::Viewer, &office, &key(number)).unwrap();
    assert_eq!(request(1), Access::Pending);
    let shown = command.list().unwrap().pending[0].key.fingerprint();
    assert_eq!(request(2), Access::Pending);

    assert!(matches!(
        command.approve(Role::Viewer, &office, &shown),
        Err(TrustError::OtherFingerprint { .. })
    ));
    assert_eq!(command.list().unwrap().pending[0].key, key(2));
    assert_eq!(request(1), Access::Pending);
}

#[test]
fn a_store_that_closes_later_does_not_bring_back_an_older_key() {
    let directory = Directory::new();
    let (first, second) = (directory.store(), directory.store());
    let request = |store: &TrustStore, text: &str, number| {
        let access = store.request(Role::Viewer, &name(text), &key(number));
        assert_eq!(access.unwrap(), Access::Pending);
    };
    request(&first, "seed", 1);
    request(&first, "office", 2);
    request(&second, "office", 3);
    second
        .approve(Role::Viewer, &name("seed"), &key(1).fingerprint())
        .unwrap();
    drop(first);

    let listing = second.list().unwrap();
    assert_eq!(pending_names(&listing), ["office"]);
    assert_eq!(listing.pending[0].key, key(3));
}

#[test]
fn a_device_that_asks_again_after_it_was_pushed_out_is_the_newest() {
    let directory = Directory::new();
    let store = directory.store();
    let request = |store: &TrustStore, number: usize| {
        let access = store.request(Role::Viewer, &name(&format!("d{number}")), &key(number));
        assert_eq!(access.unwrap(), Access::Pending);
    };
    let names = |numbers: &[usize]| -> Vec<String> {
        numbers.iter().map(|number| format!("d{number}")).collect()
    };
    for number in 0..=32 {
        request(&store, number);
    }
    assert!(!pending_names(&store.list().unwrap()).contains(&"d0".to_owned()));
    request(&store, 0);
    drop(store);

    let mut order: Vec<usize> = (2..=32).chain([0]).collect();
    assert_eq!(pending_names(&directory.list()), names(&order));
    request(&directory.store(), 33);
    order.remove(0);
    order.push(33);
    assert_eq!(pending_names(&directory.list()), names(&order));
}

#[test]
fn the_oldest_pending_goes_beyond_32_and_approved_devices_stay() {
    let directory = Directory::new();
    let store = directory.store();
    approve(&store, Role::Viewer, "office", 900);
    approve(&store, Role::Host, "home", 901);
    let names: Vec<String> = (0..40).map(|number| format!("d{number}")).collect();
    for (number, text) in names.iter().enumerate() {
        let role = ROLES[number % 2];
        let access = store.request(role, &name(text), &key(number)).unwrap();
        assert_eq!(access, Access::Pending);
        let kept = &names[(number + 1).saturating_sub(32)..=number];
        assert_eq!(pending_names(&store.list().unwrap()), kept);
    }
    drop(store);

    let listing = directory.list();
    assert_eq!(pending_names(&listing), names[8..]);
    assert_eq!(listing.viewers, [device("office", 900)]);
    assert_eq!(listing.hosts, [device("home", 901)]);
}

#[test]
fn a_request_that_could_not_be_written_is_written_by_the_next_one() {
    let directory = Directory::new();
    let store = directory.store();
    let lock = directory.0.join("trust.lock");
    fs::create_dir(&lock).unwrap();
    let request = || store.request(Role::Viewer, &name("office"), &key(1));
    assert!(matches!(request(), Err(TrustError::Io { .. })));
    fs::remove_dir(&lock).unwrap();
    assert_eq!(request().unwrap(), Access::Pending);
    assert_eq!(pending_names(&directory.list()), ["office"]);
}

#[test]
fn a_reader_never_misses_a_request_while_the_file_is_replaced() {
    let directory = Directory::new();
    let store = directory.store();
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let stop_reader = SetOnDrop(&done);
        let reader = scope.spawn(|| {
            let mut most = 0;
            while !done.load(Ordering::Relaxed) {
                let listing = directory.list();
                let found = listing.pending.iter().filter(|p| p.role == Role::Host);
                let found = found.count();
                assert!(found >= most, "{found} after {most}");
                most = found;
            }
        });
        for number in 0..31 {
            let access = store.request(Role::Host, &name(&format!("d{number}")), &key(number));
            assert_eq!(access.unwrap(), Access::Pending);
            approve(&store, Role::Viewer, &format!("d{number}"), number);
        }
        drop(stop_reader);
        reader.join().unwrap();
    });
}

#[test]
fn revoke_and_dismiss_take_away_only_what_they_name() {
    let directory = Directory::new();
    let store = directory.store();
    let (office, laptop) = (name("office"), name("laptop"));
    approve(&store, Role::Viewer, "office", 1);
    approve(&store, Role::Viewer, "laptop", 2);
    approve(&store, Role::Host, "office", 1);
    assert_eq!(
        store.request(Role::Viewer, &office, &key(3)).unwrap(),
        Access::KeyChanged
    );

    store.dismiss(Role::Viewer, &office).unwrap();
    assert!(matches!(
        store.dismiss(Role::Viewer, &office),
        Err(TrustError::NotPending { .. })
    ));
    assert!(matches!(
        store.approve(Role::Viewer, &office, &key(3).fingerprint()),
        Err(TrustError::NotPending { .. })
    ));
    assert_eq!(
        store.request(Role::Viewer, &office, &key(1)).unwrap(),
        Access::Approved
    );

    let fingerprint = key(1).fingerprint();
    let revoke = |store: &TrustStore| store.revoke(Role::Viewer, &office, &fingerprint);
    revoke(&directory.store()).unwrap();
    assert!(matches!(
        revoke(&store),
        Err(TrustError::NotApproved { .. })
    ));
    assert_eq!(
        store.list().unwrap(),
        Listing {
            viewers: vec![device("laptop", 2)],
            hosts: vec![device("office", 1)],
            pending: vec![],
        }
    );
    assert_eq!(
        store.request(Role::Viewer, &office, &key(1)).unwrap(),
        Access::Pending
    );
    assert_eq!(
        store.request(Role::Viewer, &laptop, &key(2)).unwrap(),
        Access::Approved
    );
}

#[test]
fn a_missing_file_is_an_empty_store() {
    let directory = Directory::new();
    let missing = directory.0.join("not/yet");
    let store = TrustStore::new(&missing);
    let empty = Listing {
        viewers: vec![],
        hosts: vec![],
        pending: vec![],
    };
    assert_eq!(store.list().unwrap(), empty);
    assert_eq!(store.revision().unwrap(), store.revision().unwrap());
    assert!(!missing.exists());

    let access = store.request(Role::Host, &name("home"), &key(1)).unwrap();
    assert_eq!(access, Access::Pending);
    let mode = fs::metadata(&missing).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn a_request_is_in_the_file_when_it_is_answered() {
    let directory = Directory::new();
    let (noa, command) = (directory.store(), directory.store());
    for number in 0..5 {
        let text = format!("d{number}");
        let access = noa.request(Role::Viewer, &name(&text), &key(number));
        assert_eq!(access.unwrap(), Access::Pending);
        assert_eq!(pending_names(&command.list().unwrap()).last(), Some(&text));
    }
}

#[test]
fn a_repeated_or_approved_request_writes_nothing_and_keeps_its_place() {
    let directory = Directory::new();
    let store = directory.store();
    approve(&store, Role::Viewer, "office", 1);
    let requests = [
        ("office", 1, Access::Approved),
        ("first", 2, Access::Pending),
        ("office", 3, Access::KeyChanged),
        ("last", 4, Access::Pending),
    ];
    let request_all = || {
        for (text, number, expected) in requests {
            let access = store.request(Role::Viewer, &name(text), &key(number));
            assert_eq!(access.unwrap(), expected, "{text}");
        }
    };
    request_all();
    let (revision, listing) = (store.revision().unwrap(), store.list().unwrap());
    assert_eq!(pending_names(&listing), ["first", "office", "last"]);
    request_all();
    assert_eq!(store.revision().unwrap(), revision);
    assert_eq!(store.list().unwrap(), listing);
}

#[test]
fn a_clock_that_was_set_back_does_not_reorder_requests() {
    let directory = Directory::new();
    let store = directory.store();
    let request = |text: &str, number| {
        let access = store.request(Role::Viewer, &name(text), &key(number));
        assert_eq!(access.unwrap(), Access::Pending);
    };
    request("before", 1);
    let requested_at = store.list().unwrap().pending[0].requested_at_unix_ms;
    let later = requested_at + 3_600_000;
    let text = directory
        .text()
        .replace(&requested_at.to_string(), &later.to_string());
    fs::write(directory.file(), text).unwrap();
    assert_eq!(store.list().unwrap().pending[0].requested_at_unix_ms, later);

    let expected: Vec<String> = (0..32).map(|number| format!("d{number}")).collect();
    request(&expected[0], 0);
    assert_eq!(pending_names(&store.list().unwrap()), ["before", "d0"]);
    for (number, text) in expected.iter().enumerate().skip(1) {
        request(text, number);
    }
    assert_eq!(pending_names(&store.list().unwrap()), expected);
}

#[test]
fn revoking_keeps_the_pending_request_and_both_its_fingerprints() {
    let directory = Directory::new();
    let store = directory.store();
    let office = name("office");
    let request = |number| store.request(Role::Viewer, &office, &key(number)).unwrap();
    approve(&store, Role::Viewer, "office", 1);
    assert_eq!(request(2), Access::KeyChanged);
    let pending = store.list().unwrap().pending;
    store
        .revoke(Role::Viewer, &office, &key(1).fingerprint())
        .unwrap();
    let listing = store.list().unwrap();
    assert_eq!((listing.viewers, listing.pending), (vec![], pending));

    for number in [2, 3] {
        assert_eq!(request(number), Access::Pending);
        let [pending] = &store.list().unwrap().pending[..] else {
            panic!("one request is pending");
        };
        assert_eq!(pending.key, key(number));
        assert_eq!(pending.previously_approved, Some(key(1).fingerprint()));
    }
    store
        .approve(Role::Viewer, &office, &key(3).fingerprint())
        .unwrap();
    assert_eq!(request(3), Access::Approved);
}

#[test]
fn revoking_takes_away_only_the_key_of_the_given_fingerprint() {
    for role in ROLES {
        let directory = Directory::new();
        let store = directory.store();
        let office = name("office");
        approve(&store, role, "office", 1);
        let shown = key(1).fingerprint();
        approve(&store, role, "office", 2);
        let before = directory.text();

        let refused = store.revoke(role, &office, &shown).unwrap_err();
        assert_eq!(
            refused.to_string(),
            format!(
                "the {role} office is now approved with another key; \
                 compare its fingerprint again"
            )
        );
        assert_eq!(directory.text(), before);
        assert_eq!(
            store.request(role, &office, &key(2)).unwrap(),
            Access::Approved
        );

        store.revoke(role, &office, &key(2).fingerprint()).unwrap();
        assert_eq!(
            store.request(role, &office, &key(2)).unwrap(),
            Access::Pending
        );
    }
}

type Operation = fn(&TrustStore) -> Result<(), TrustError>;

const CHANGES: [(&str, Operation); 4] = [
    ("request", |store| {
        store
            .request(Role::Viewer, &name("new"), &key(9))
            .map(|access| assert_eq!(access, Access::Pending))
    }),
    ("approve", |store| {
        store.approve(Role::Viewer, &name("office"), &key(2).fingerprint())
    }),
    ("revoke", |store| {
        store.revoke(Role::Viewer, &name("office"), &key(1).fingerprint())
    }),
    ("dismiss", |store| {
        store.dismiss(Role::Viewer, &name("office"))
    }),
];

fn office_approved_and_asking_with_another_key(directory: &Directory) -> TrustStore {
    let store = directory.store();
    approve(&store, Role::Viewer, "office", 1);
    let access = store.request(Role::Viewer, &name("office"), &key(2));
    assert_eq!(access.unwrap(), Access::KeyChanged);
    store
}

#[test]
fn a_change_that_cannot_be_saved_fails_and_changes_nothing() {
    for (operation, change) in CHANGES {
        let directory = Directory::new();
        let store = office_approved_and_asking_with_another_key(&directory);
        let before = directory.text();
        let obstacle = directory.0.join("trust.json.new");
        fs::create_dir(&obstacle).unwrap();
        let result = change(&store);
        assert!(
            matches!(result, Err(TrustError::Io { .. })),
            "{operation}: {result:?}"
        );
        assert_eq!(directory.text(), before, "{operation}");
        fs::remove_dir(&obstacle).unwrap();
        change(&store).unwrap();
        assert_ne!(directory.text(), before, "{operation}");
    }
}

#[test]
fn a_saved_change_succeeds_in_a_directory_that_cannot_be_opened() {
    for (operation, change) in CHANGES {
        let directory = Directory::new();
        let store = office_approved_and_asking_with_another_key(&directory);
        let before = directory.text();
        let set_mode = |mode| {
            fs::set_permissions(&directory.0, fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(0o300);
        let result = change(&store);
        set_mode(0o700);
        assert!(result.is_ok(), "{operation}: {result:?}");
        assert_ne!(directory.text(), before, "{operation}");
    }
}

fn assert_grants_nothing_and_stays(directory: &Directory, text: &str, is_newer: bool) {
    fs::write(directory.file(), text).unwrap();
    let store = directory.store();
    let office = name("office");
    let mut results = vec![
        ("list", store.list().map(drop)),
        ("revision", store.revision().map(drop)),
        (
            "approved request",
            store.request(Role::Viewer, &office, &key(1)).map(drop),
        ),
    ];
    results.extend(CHANGES.map(|(operation, change)| (operation, change(&store))));
    for (operation, result) in results {
        let expected = match &result {
            Err(TrustError::Damaged { path, .. }) => !is_newer && *path == directory.file(),
            Err(TrustError::OtherVersion { found, .. }) => is_newer && *found == 2,
            _ => false,
        };
        assert!(expected, "{operation}: {result:?} for {text}");
    }
    assert_eq!(directory.text(), text);
}

#[test]
fn a_damaged_or_newer_file_grants_nothing_and_is_not_overwritten() {
    let directory = Directory::new();
    office_approved_and_asking_with_another_key(&directory);
    let good = directory.text();
    let office = serde_json::to_string(&device("office", 3)).unwrap();
    let pending = serde_json::to_string(&directory.list().pending[0]).unwrap();
    let previously_approved = format!(
        ",\n      \"previously_approved\": \"{}\"",
        key(1).fingerprint()
    );
    let edits = [
        ("\"version\": 1,", ""),
        ("\"version\": 1,", "\"version\": 1, \"version\": 1,"),
        ("\"version\": 1,", "\"version\": 1, \"generation\": 1,"),
        ("\"version\": 1", "\"version\": \"1\""),
        ("\"hosts\": [],", ""),
        ("\"hosts\"", "\"machines\""),
        (
            "\"viewers\": [\n    {",
            "\"viewers\": [\n    {\"admin\": true,",
        ),
        (
            "\"role\": \"viewer\",",
            "\"role\": \"viewer\", \"seen\": true,",
        ),
        ("\"role\": \"viewer\"", "\"role\": \"admin\""),
        ("office", "Office\\u001b[2J"),
        ("ssh-ed25519 AAAA", "ssh-ed25519 AAAB"),
        ("SHA256:", "MD5:"),
        (&previously_approved, ""),
        ("\"viewers\": [", &format!("\"viewers\": [{office},")),
        ("\"hosts\": [", &format!("\"hosts\": [{office},{office}")),
        ("\"pending\": [", &format!("\"pending\": [{pending},")),
    ];
    for (from, to) in edits {
        let damaged = good.replace(from, to);
        assert_ne!(damaged, good, "{from}");
        assert_grants_nothing_and_stays(&directory, &damaged, false);
    }
    for damaged in ["null", "{}", &format!("{good}{{}}")] {
        assert_grants_nothing_and_stays(&directory, damaged, false);
    }
    for newer in [
        &good.replace("\"version\": 1", "\"version\": 2"),
        r#"{"version": 2, "trusted": {}}"#,
    ] {
        assert_grants_nothing_and_stays(&directory, newer, true);
    }
}

#[test]
fn a_file_cut_short_anywhere_grants_nothing_and_is_not_overwritten() {
    let directory = Directory::new();
    office_approved_and_asking_with_another_key(&directory);
    let good = directory.text();
    for length in 0..good.trim_end().len() {
        assert_grants_nothing_and_stays(&directory, &good[..length], false);
    }
}

#[test]
fn a_file_with_33_pending_is_damaged_and_one_with_32_is_not() {
    let directory = Directory::new();
    office_approved_and_asking_with_another_key(&directory);
    let good = directory.text();
    let pending = serde_json::to_string(&directory.list().pending[0]).unwrap();
    let with_pending = |count: usize| {
        let more: String = (1..count)
            .map(|number| pending.replace("office", &format!("d{number}")) + ",")
            .collect();
        good.replace("\"pending\": [", &format!("\"pending\": [{more}"))
    };
    fs::write(directory.file(), with_pending(32)).unwrap();
    assert_eq!(directory.list().pending.len(), 32);
    assert_grants_nothing_and_stays(&directory, &with_pending(33), false);
}

#[test]
fn the_file_is_private_and_replaced_whole() {
    let directory = Directory::new();
    let store = directory.store();
    approve(&store, Role::Viewer, "d0", 0);
    fs::set_permissions(directory.file(), fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(directory.0.join("trust.json.new"), "left by a crash").unwrap();
    let old = fs::File::open(directory.file()).unwrap();
    let old_text = fs::read_to_string(directory.file()).unwrap();

    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let stop_reader = SetOnDrop(&done);
        let reader = scope.spawn(|| {
            let mut most = 0;
            while !done.load(Ordering::Relaxed) {
                let found = directory.list().viewers.len();
                assert!(found >= most, "{found} after {most}");
                most = found;
            }
        });
        for number in 1..20 {
            approve(&store, Role::Viewer, &format!("d{number}"), number);
        }
        for number in 20..23 {
            let access = store.request(Role::Host, &name(&format!("d{number}")), &key(number));
            assert_eq!(access.unwrap(), Access::Pending);
        }
        drop(stop_reader);
        reader.join().unwrap();
    });

    assert_eq!(std::io::read_to_string(old).unwrap(), old_text);
    let mut left: Vec<_> = fs::read_dir(&directory.0)
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|entry| (entry.file_name(), entry.metadata().unwrap().mode() & 0o777))
        .collect();
    left.sort();
    assert_eq!(
        left,
        [("trust.json".into(), 0o600), ("trust.lock".into(), 0o600)]
    );
}

#[test]
fn writers_with_their_own_stores_lose_no_entry() {
    const WRITERS: usize = 4;
    const DEVICES: usize = 8;
    let directory = Directory::new();
    let start = Barrier::new(WRITERS);
    thread::scope(|scope| {
        for writer in 0..WRITERS {
            let (directory, start) = (&directory, &start);
            scope.spawn(move || {
                let store = directory.store();
                start.wait();
                for device in 0..DEVICES {
                    let number = writer * DEVICES + device;
                    let text = format!("d{number}");
                    let role = ROLES[device % 2];
                    if device < 6 {
                        approve(&store, role, &text, number);
                    } else {
                        let access = store.request(role, &name(&text), &key(number));
                        assert_eq!(access.unwrap(), Access::Pending);
                    }
                }
            });
        }
    });

    let listing = directory.list();
    let sorted = |mut names: Vec<String>| {
        names.sort();
        names
    };
    let names = |devices: &[ApprovedDevice]| {
        sorted(
            devices
                .iter()
                .map(|device| device.name.to_string())
                .collect(),
        )
    };
    let expected = |wanted: &[usize]| {
        sorted(
            (0..WRITERS * DEVICES)
                .filter(|number| wanted.contains(&(number % DEVICES)))
                .map(|number| format!("d{number}"))
                .collect(),
        )
    };
    assert_eq!(names(&listing.viewers), expected(&[0, 2, 4]));
    assert_eq!(names(&listing.hosts), expected(&[1, 3, 5]));
    assert_eq!(sorted(pending_names(&listing)), expected(&[6, 7]));
}

#[test]
fn the_revision_changes_when_another_store_writes_and_only_then() {
    let directory = Directory::new();
    let watching = directory.store();
    let writing = directory.store();
    let mut seen = vec![watching.revision().unwrap()];
    let mut expect_change = |step: &str| {
        let revision = watching.revision().unwrap();
        assert!(!seen.contains(&revision), "{step}");
        assert_eq!(watching.revision().unwrap(), revision, "{step}");
        seen.push(revision);
    };
    let office = name("office");
    let request = || writing.request(Role::Viewer, &office, &key(1)).unwrap();

    assert_eq!(request(), Access::Pending);
    expect_change("request");
    writing
        .approve(Role::Viewer, &office, &key(1).fingerprint())
        .unwrap();
    expect_change("approve");
    let approved = watching.revision().unwrap();
    assert_eq!(request(), Access::Approved);
    writing.list().unwrap();
    assert!(writing.dismiss(Role::Viewer, &office).is_err());
    assert_eq!(watching.revision().unwrap(), approved);
    writing
        .revoke(Role::Viewer, &office, &key(1).fingerprint())
        .unwrap();
    expect_change("revoke");
    for number in 2..6 {
        let access = writing.request(Role::Host, &office, &key(number)).unwrap();
        assert_eq!(access, Access::Pending);
        expect_change("another request");
    }
}
