use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noa_remote::device::{DeviceName, PublicKey};
use noa_remote::trust::{Access, ApprovedDevice, Listing, Role, TrustError, TrustStore};

const DEADLINE: Duration = Duration::from_secs(120);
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

    fn requests(&self) -> PathBuf {
        self.0.join("trust.requests")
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
    assert_eq!((&pending.key, &pending.approved_key), (&key(1), &None));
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
            store.revoke(other, &mini),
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
    assert_eq!(
        pending.approved_key.as_ref().map(PublicKey::fingerprint),
        Some(key(1).fingerprint())
    );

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
fn an_unwritten_key_change_already_refuses_the_old_fingerprint() {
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
fn a_flood_of_requests_rewrites_the_file_at_most_once_a_second() {
    let directory = Directory::new();
    let stores = [directory.store(), directory.store()];
    let started = Instant::now();
    let mut rewrites: Vec<SystemTime> = Vec::new();
    let mut last = 0;
    for number in 0.. {
        let text = name(&format!("d{number}"));
        let access = stores[number % 2].request(Role::Viewer, &text, &key(number));
        assert_eq!(access.unwrap(), Access::Pending);
        last = number;
        let modified = fs::metadata(directory.file()).unwrap().modified().unwrap();
        if rewrites.last() != Some(&modified) {
            rewrites.push(modified);
        }
        if rewrites.len() == 3 {
            break;
        }
        assert!(started.elapsed() < DEADLINE, "{rewrites:?}");
    }
    for pair in rewrites.windows(2) {
        let apart = pair[1].duration_since(pair[0]).unwrap();
        assert!(apart >= Duration::from_millis(990), "{apart:?}");
    }
    assert!(last > 3, "{last}");

    drop(stores);
    assert!(pending_names(&directory.list()).contains(&format!("d{last}")));
}

#[test]
fn a_request_held_back_by_the_limit_reaches_another_process_by_itself() {
    let directory = Directory::new();
    let noa = directory.store();
    let command = directory.store();
    for (number, text) in ["first", "second"].into_iter().enumerate() {
        let access = noa.request(Role::Viewer, &name(text), &key(number));
        assert_eq!(access.unwrap(), Access::Pending);
    }
    let started = Instant::now();
    while pending_names(&command.list().unwrap()) != ["first", "second"] {
        assert!(started.elapsed() < DEADLINE);
        thread::sleep(Duration::from_millis(5));
    }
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
fn a_request_that_succeeds_is_saved_and_one_that_is_not_saved_fails() {
    for obstacle in ["trust.json.new", "trust.requests"] {
        let directory = Directory::new();
        let store = directory.store();
        let first = store.request(Role::Viewer, &name("first"), &key(1));
        assert_eq!(first.unwrap(), Access::Pending);
        fs::create_dir(directory.0.join(obstacle)).unwrap();
        let access = store.request(Role::Viewer, &name("office"), &key(2));
        drop(store);
        fs::remove_dir(directory.0.join(obstacle)).unwrap();

        let saved = pending_names(&directory.list()).contains(&"office".to_owned());
        assert_eq!(access.is_ok(), saved, "{obstacle}: {access:?}");
    }
}

fn request_until_one_is_appended(directory: &Directory) -> Vec<String> {
    let store = directory.store();
    let started = Instant::now();
    let mut requested = Vec::new();
    while !directory.requests().exists() {
        assert!(started.elapsed() < DEADLINE);
        let text = format!("d{}", requested.len());
        let access = store.request(Role::Viewer, &name(&text), &key(requested.len()));
        assert_eq!(access.unwrap(), Access::Pending);
        requested.push(text);
    }
    requested.split_off(requested.len().saturating_sub(32))
}

#[test]
fn an_appended_request_cut_short_by_a_crash_hides_no_other() {
    let directory = Directory::new();
    let mut expected = request_until_one_is_appended(&directory);
    let whole = fs::read(directory.requests()).unwrap();
    let cut = [&whole[..], &whole[..whole.len() / 2]].concat();
    fs::write(directory.requests(), cut).unwrap();
    assert_eq!(pending_names(&directory.list()), expected);

    for text in ["next", "last"] {
        let access = directory
            .store()
            .request(Role::Host, &name(text), &key(700));
        assert_eq!(access.unwrap(), Access::Pending);
        expected.push(text.to_owned());
        let kept = &expected[expected.len().saturating_sub(32)..];
        assert_eq!(pending_names(&directory.list()), kept);
    }
}

#[test]
fn appended_requests_left_by_a_crash_after_a_rewrite_do_not_come_back() {
    let directory = Directory::new();
    let requested = request_until_one_is_appended(&directory);
    let left = fs::read(directory.requests()).unwrap();
    for text in &requested {
        directory
            .store()
            .dismiss(Role::Viewer, &name(text))
            .unwrap();
    }
    assert!(!directory.requests().exists());
    fs::write(directory.requests(), left).unwrap();
    assert_eq!(directory.list().pending, []);
}

#[test]
fn a_reader_never_misses_a_request_that_a_rewrite_moves_into_the_file() {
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
fn damaged_appended_requests_grant_nothing_and_are_not_overwritten() {
    let directory = Directory::new();
    approve(&directory.store(), Role::Viewer, "office", 1);
    let good = fs::read(directory.file()).unwrap();
    fs::write(directory.requests(), "{}\n").unwrap();
    let (store, office) = (directory.store(), name("office"));
    for result in [
        store.request(Role::Viewer, &office, &key(1)).map(drop),
        store.request(Role::Viewer, &name("new"), &key(3)).map(drop),
        store.revoke(Role::Viewer, &office),
        store.list().map(drop),
    ] {
        assert!(
            matches!(&result, Err(TrustError::Damaged { path, .. }) if *path == directory.requests()),
            "{result:?}"
        );
    }
    assert_eq!(fs::read(directory.file()).unwrap(), good);
    assert_eq!(fs::read(directory.requests()).unwrap(), b"{}\n");
}

fn change_the_key_of_office_until_one_is_appended(directory: &Directory) -> [usize; 2] {
    let store = directory.store();
    let first = store.request(Role::Viewer, &name("office"), &key(1));
    assert_eq!(first.unwrap(), Access::Pending);
    approve(&store, Role::Viewer, "known", 0);
    let started = Instant::now();
    let mut newest = 1;
    while !directory.requests().exists() {
        assert!(started.elapsed() < DEADLINE);
        newest += 1;
        let access = store.request(Role::Viewer, &name("office"), &key(newest));
        assert_eq!(access.unwrap(), Access::Pending);
    }
    [newest - 1, newest]
}

fn with_generation(line: &str, change: impl Fn(u64) -> u64) -> String {
    let (generation, rest) = line
        .strip_prefix("{\"generation\":")
        .and_then(|line| line.split_once(','))
        .unwrap();
    let generation = change(generation.parse().unwrap());
    format!("{{\"generation\":{generation},{rest}")
}

#[test]
fn appended_requests_no_crash_can_leave_are_damage_and_keep_the_replaced_key_out() {
    type Damage = fn(&str) -> String;
    let damages: [(&str, Damage); 4] = [
        ("newline overwritten", |line| line.replace('\n', "!")),
        ("text after the request", |line| line.replace('\n', "!\n")),
        ("generation ahead of the file", |line| {
            with_generation(line, |generation| generation + 1)
        }),
        ("generation going back", |line| {
            line.to_owned() + &with_generation(line, |generation| generation - 1)
        }),
    ];
    for (damage, apply) in damages {
        let directory = Directory::new();
        let [replaced, _] = change_the_key_of_office_until_one_is_appended(&directory);
        let file = fs::read(directory.file()).unwrap();
        let requests = apply(&fs::read_to_string(directory.requests()).unwrap());
        fs::write(directory.requests(), &requests).unwrap();

        let (store, office) = (directory.store(), name("office"));
        for result in [
            store
                .request(Role::Viewer, &name("known"), &key(0))
                .map(drop),
            store
                .request(Role::Viewer, &name("new"), &key(700))
                .map(drop),
            store.approve(Role::Viewer, &office, &key(replaced).fingerprint()),
            store.revoke(Role::Viewer, &name("known")),
            store.dismiss(Role::Viewer, &office),
            store.list().map(drop),
        ] {
            assert!(
                matches!(&result, Err(TrustError::Damaged { path, .. }) if *path == directory.requests()),
                "{damage}: {result:?}"
            );
        }
        assert_eq!(fs::read(directory.file()).unwrap(), file, "{damage}");
        assert_eq!(
            fs::read_to_string(directory.requests()).unwrap(),
            requests,
            "{damage}"
        );
    }
}

#[test]
fn an_appended_request_that_lost_only_its_newline_still_counts() {
    let directory = Directory::new();
    let [replaced, newest] = change_the_key_of_office_until_one_is_appended(&directory);
    let line = fs::read_to_string(directory.requests()).unwrap();
    fs::write(directory.requests(), line.trim_end()).unwrap();

    let (store, office) = (directory.store(), name("office"));
    assert!(matches!(
        store.approve(Role::Viewer, &office, &key(replaced).fingerprint()),
        Err(TrustError::OtherFingerprint { .. })
    ));
    let access = store.request(Role::Viewer, &name("next"), &key(700));
    assert_eq!(access.unwrap(), Access::Pending);
    let listing = directory.list();
    assert_eq!(pending_names(&listing), ["office", "next"]);
    assert_eq!(listing.pending[0].key, key(newest));
}

#[test]
fn a_missing_file_is_an_empty_store_also_when_appended_requests_are_left() {
    let directory = Directory::new();
    let [_, newest] = change_the_key_of_office_until_one_is_appended(&directory);
    fs::remove_file(directory.file()).unwrap();
    let store = directory.store();
    let listing = store.list().unwrap();
    assert_eq!((listing.viewers, listing.pending), (vec![], vec![]));
    assert!(matches!(
        store.approve(Role::Viewer, &name("office"), &key(newest).fingerprint()),
        Err(TrustError::NotPending { .. })
    ));
    let access = store.request(Role::Viewer, &name("new"), &key(700));
    assert_eq!(access.unwrap(), Access::Pending);
    assert_eq!(pending_names(&directory.list()), ["new"]);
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

    directory.store().revoke(Role::Viewer, &office).unwrap();
    assert!(matches!(
        store.revoke(Role::Viewer, &office),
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
fn a_damaged_or_newer_file_grants_nothing_and_is_not_overwritten() {
    let directory = Directory::new();
    approve(&directory.store(), Role::Viewer, "office", 1);
    let good = fs::read_to_string(directory.file()).unwrap();
    let newer = good.replace("\"version\": 1", "\"version\": 2");
    let newer_shape = r#"{"version": 2, "trusted": {}}"#.to_owned();
    let entry = serde_json::to_string(&device("office", 2)).unwrap();
    let too_many: Vec<String> = (0..33)
        .map(|number| {
            let key = key(number);
            format!(
                r#"{{"role":"viewer","name":"d{number}","key":"{key}","requested_at_unix_ms":1}}"#
            )
        })
        .collect();
    let damaged = [
        String::new(),
        "null".to_owned(),
        good[..good.len() / 2].to_owned(),
        good.replace("\"version\": 1,", ""),
        good.replace("\"hosts\": [],", ""),
        good.replace("\"hosts\"", "\"machines\""),
        good.replace("office", "Office\\u001b[2J"),
        good.replace("ssh-ed25519 AAAA", "ssh-ed25519 AAAB"),
        good.replace("\"viewers\": [", &format!("\"viewers\": [{entry},")),
        good.replace(
            "\"pending\": []",
            &format!("\"pending\": [{}]", too_many.join(",")),
        ),
    ];
    let files = damaged
        .iter()
        .map(|text| (text, false))
        .chain([(&newer, true), (&newer_shape, true)]);
    for (text, is_newer) in files {
        assert_ne!(*text, good);
        fs::write(directory.file(), text).unwrap();
        let store = directory.store();
        let (office, fingerprint) = (name("office"), key(1).fingerprint());
        let results = [
            store.request(Role::Viewer, &office, &key(1)).map(drop),
            store.request(Role::Viewer, &name("new"), &key(3)).map(drop),
            store.approve(Role::Viewer, &office, &fingerprint),
            store.revoke(Role::Viewer, &office),
            store.dismiss(Role::Viewer, &office),
            store.list().map(drop),
        ];
        drop(store);
        for result in results {
            let expected = match &result {
                Err(TrustError::Damaged { .. }) => !is_newer,
                Err(TrustError::OtherVersion { found, .. }) => is_newer && *found == 2,
                _ => false,
            };
            assert!(expected, "{result:?} for {text}");
        }
        assert_eq!(fs::read_to_string(directory.file()).unwrap(), *text);
    }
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
    writing.revoke(Role::Viewer, &office).unwrap();
    expect_change("revoke");
    for number in 2..6 {
        let access = writing.request(Role::Host, &office, &key(number)).unwrap();
        assert_eq!(access, Access::Pending);
        expect_change("another request");
    }
}
