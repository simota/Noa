pub(super) trait SleepBlocker {
    fn set_blocked(&mut self, blocked: bool);
}

#[cfg(target_os = "linux")]
pub(in crate::app) use linux::SystemWatch;
#[cfg(target_os = "macos")]
pub(super) use macos::IdleSleepAssertion;
#[cfg(target_os = "macos")]
pub(in crate::app) use macos::SystemWatch;
#[cfg(not(target_os = "macos"))]
pub(super) use other::IdleSleepAssertion;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(in crate::app) use other::SystemWatch;

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
    use objc2_foundation::NSString;

    use super::SleepBlocker;

    /// `kIOPMAssertionTypePreventUserIdleSystemSleep` of `IOKit/pwr_mgt/IOPMLib.h`:
    /// the system stays awake and the display may sleep.
    const PREVENT_IDLE_SYSTEM_SLEEP: &str = "PreventUserIdleSystemSleep";
    /// `kIOPMAssertionLevelOn` of `IOKit/pwr_mgt/IOPMLib.h`.
    const ASSERTION_LEVEL_ON: u32 = 255;
    /// `kNotifySCNetworkChange` of `notify_keys.h`.
    const NETWORK_CHANGE: &str = "com.apple.system.config.network_change";
    /// `CFNotificationSuspensionBehaviorDeliverImmediately` of `CFNotificationCenter.h`.
    const DELIVER_IMMEDIATELY: isize = 4;

    type NotificationCallback =
        extern "C" fn(*const c_void, *const c_void, *const c_void, *const c_void, *const c_void);

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: *const NSString,
            level: u32,
            name: *const NSString,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFNotificationCenterGetDarwinNotifyCenter() -> *const c_void;
        fn CFNotificationCenterAddObserver(
            center: *const c_void,
            observer: *const c_void,
            callback: NotificationCallback,
            name: *const NSString,
            object: *const c_void,
            suspension: isize,
        );
        fn CFNotificationCenterRemoveEveryObserver(center: *const c_void, observer: *const c_void);
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        static NSWorkspaceDidWakeNotification: &'static NSString;
    }

    #[derive(Default)]
    pub(in crate::app::remote_host) struct IdleSleepAssertion(Option<u32>);

    impl SleepBlocker for IdleSleepAssertion {
        fn set_blocked(&mut self, blocked: bool) {
            if let Some(id) = self.0.take() {
                // SAFETY: `id` came from IOPMAssertionCreateWithName and is released once.
                unsafe { IOPMAssertionRelease(id) };
            }
            if blocked {
                let kind = NSString::from_str(PREVENT_IDLE_SYSTEM_SLEEP);
                let name = NSString::from_str("Noa: a remote device is connected");
                let mut id = 0;
                // SAFETY: NSString is toll-free bridged to CFString, and `id` is writable.
                let failed = unsafe {
                    IOPMAssertionCreateWithName(&*kind, ASSERTION_LEVEL_ON, &*name, &mut id)
                };
                if failed == 0 {
                    self.0 = Some(id);
                } else {
                    log::warn!("remote host: cannot keep the system awake: {failed:#x}");
                }
            }
        }
    }

    struct Ivars {
        changed: Box<dyn Fn()>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and `Observer` has no Drop.
        #[unsafe(super(NSObject))]
        #[name = "NoaSystemWatch"]
        #[ivars = Ivars]
        struct Observer;

        impl Observer {
            #[unsafe(method(didWake:))]
            fn did_wake(&self, _notification: &AnyObject) {
                (self.ivars().changed)();
            }
        }
    );

    extern "C" fn network_changed(
        _center: *const c_void,
        observer: *const c_void,
        _name: *const c_void,
        _object: *const c_void,
        _information: *const c_void,
    ) {
        // SAFETY: SystemWatch registers a live Observer and removes it before it is freed.
        // Both happen on the main thread, where the Darwin center calls back.
        let observer = unsafe { &*observer.cast::<Observer>() };
        (observer.ivars().changed)();
    }

    pub(in crate::app) struct SystemWatch(Retained<Observer>);

    impl SystemWatch {
        pub(in crate::app::remote_host) fn new(changed: Box<dyn Fn()>) -> Self {
            let allocated = Observer::alloc().set_ivars(Ivars { changed });
            // SAFETY: NSObject's init takes no arguments.
            let observer: Retained<Observer> = unsafe { msg_send![super(allocated), init] };
            if let Some(center) = workspace_center() {
                // SAFETY: `didWake:` takes one object, and Drop removes the observer.
                unsafe {
                    let _: () = msg_send![
                        &*center,
                        addObserver: &*observer,
                        selector: sel!(didWake:),
                        name: NSWorkspaceDidWakeNotification,
                        object: std::ptr::null::<AnyObject>()
                    ];
                }
            }
            // SAFETY: the observer outlives its registration, which Drop ends, and
            // NSString is toll-free bridged to CFString.
            unsafe {
                CFNotificationCenterAddObserver(
                    CFNotificationCenterGetDarwinNotifyCenter(),
                    Retained::as_ptr(&observer).cast(),
                    network_changed,
                    &*NSString::from_str(NETWORK_CHANGE),
                    std::ptr::null(),
                    DELIVER_IMMEDIATELY,
                );
            }
            Self(observer)
        }
    }

    impl Drop for SystemWatch {
        fn drop(&mut self) {
            // SAFETY: both centers accept an observer that they know.
            unsafe {
                if let Some(center) = workspace_center() {
                    let _: () = msg_send![&*center, removeObserver: &*self.0];
                }
                CFNotificationCenterRemoveEveryObserver(
                    CFNotificationCenterGetDarwinNotifyCenter(),
                    Retained::as_ptr(&self.0).cast(),
                );
            }
        }
    }

    fn workspace_center() -> Option<Retained<AnyObject>> {
        let workspace_class = AnyClass::get(c"NSWorkspace")?;
        // SAFETY: both getters take no arguments and return objects that live on.
        unsafe {
            let workspace: Option<Retained<AnyObject>> =
                msg_send![workspace_class, sharedWorkspace];
            msg_send![&*workspace?, notificationCenter]
        }
    }

    #[cfg(test)]
    mod tests {
        use std::cell::Cell;
        use std::process::Command;
        use std::rc::Rc;

        use super::*;

        #[test]
        fn a_wake_of_the_system_and_a_network_change_are_told_until_the_watch_ends() {
            let told = Rc::new(Cell::new(0));
            let watch = SystemWatch::new(Box::new({
                let told = Rc::clone(&told);
                move || told.set(told.get() + 1)
            }));
            let center = workspace_center().unwrap();
            let post = || {
                // SAFETY: the name is a constant string and the object may be nil.
                unsafe {
                    let _: () = msg_send![
                        &*center,
                        postNotificationName: NSWorkspaceDidWakeNotification,
                        object: std::ptr::null::<AnyObject>()
                    ];
                }
            };
            post();
            assert_eq!(told.get(), 1);
            let nothing = std::ptr::null();
            let observer = Retained::as_ptr(&watch.0).cast();
            network_changed(nothing, observer, nothing, nothing, nothing);
            assert_eq!(told.get(), 2);
            drop(watch);
            post();
            assert_eq!(told.get(), 2);
        }

        #[test]
        fn the_system_lists_the_assertion_while_it_is_held() {
            let is_listed = || {
                let listed = Command::new("/usr/bin/pmset")
                    .args(["-g", "assertions"])
                    .output()
                    .unwrap();
                let ours = format!("pid {}(", std::process::id());
                String::from_utf8_lossy(&listed.stdout)
                    .lines()
                    .any(|line| line.contains(&ours) && line.contains(PREVENT_IDLE_SYSTEM_SLEEP))
            };
            let mut assertion = IdleSleepAssertion::default();
            assert!(!is_listed());
            assertion.set_blocked(true);
            assert!(is_listed());
            assertion.set_blocked(false);
            assert!(!is_listed());
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod other {
    use std::process::{Child, Command, Stdio};

    use super::SleepBlocker;

    /// systemd-inhibit(1) holds the lock while its command runs, and `cat` ends when
    /// this process closes its end of the pipe or dies.
    #[derive(Default)]
    pub(in crate::app::remote_host) struct IdleSleepAssertion(Option<Child>);

    impl SleepBlocker for IdleSleepAssertion {
        fn set_blocked(&mut self, blocked: bool) {
            if let Some(mut child) = self.0.take() {
                drop(child.stdin.take());
                let _ = child.kill();
                let _ = child.wait();
            }
            if blocked {
                let inhibitor = Command::new("systemd-inhibit")
                    .args(["--what=idle", "--who=Noa", "--mode=block"])
                    .args(["--why=A remote device is connected", "cat"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                match inhibitor {
                    Ok(child) => self.0 = Some(child),
                    Err(error) => {
                        log::warn!("remote host: cannot keep the system awake: {error}");
                    }
                }
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub(in crate::app) struct SystemWatch;

    #[cfg(not(target_os = "linux"))]
    impl SystemWatch {
        pub(in crate::app::remote_host) fn new(_changed: Box<dyn Fn()>) -> Self {
            Self
        }
    }
}

#[cfg(any(target_os = "linux", test))]
mod changes {
    use std::fs::File;
    use std::io::{self, PipeReader, PipeWriter, Read};
    use std::os::fd::{AsRawFd, RawFd};
    use std::thread::JoinHandle;
    use std::time::Duration;

    const NETWORK_SETTLES: Duration = Duration::from_millis(200);

    pub(super) struct Changes<Routes> {
        pub(super) clock: Option<File>,
        pub(super) network: Option<File>,
        pub(super) routes: Box<dyn Fn() -> Routes + Send>,
        pub(super) changed: Box<dyn Fn() + Send>,
    }

    pub(super) struct Watching {
        ends: Option<PipeWriter>,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for Watching {
        fn drop(&mut self) {
            drop(self.ends.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    impl<Routes: PartialEq + 'static> Changes<Routes> {
        pub(super) fn watch(self) -> io::Result<Watching> {
            let (ended, ends) = io::pipe()?;
            let thread = std::thread::Builder::new()
                .name("noa-system-watch".to_owned())
                .spawn(move || self.tell_until(&ended))?;
            Ok(Watching {
                ends: Some(ends),
                thread: Some(thread),
            })
        }

        fn tell_until(self, ended: &PipeReader) {
            let mut known = (self.routes)();
            loop {
                let ready = wait(
                    [
                        ended.as_raw_fd(),
                        self.clock.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                        self.network.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                    ],
                    None,
                );
                let [has_ended, clock_was_set, network_spoke] = match ready {
                    Ok(ready) => ready,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return log::warn!("system watch: {error}"),
                };
                if has_ended {
                    return;
                }
                if clock_was_set {
                    drain(self.clock.as_ref());
                }
                let mut has_moved = false;
                if network_spoke {
                    if let Ok([true]) = wait([ended.as_raw_fd()], Some(NETWORK_SETTLES)) {
                        return;
                    }
                    drain(self.network.as_ref());
                    let routes = (self.routes)();
                    has_moved = routes != known;
                    known = routes;
                }
                if clock_was_set || has_moved {
                    (self.changed)();
                }
            }
        }
    }

    fn wait<const N: usize>(files: [RawFd; N], within: Option<Duration>) -> io::Result<[bool; N]> {
        let within = within.map_or(-1, |within| within.as_millis() as libc::c_int);
        let mut polled = files.map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `polled` holds N entries, and poll(2) skips a negative descriptor.
        if unsafe { libc::poll(polled.as_mut_ptr(), N as libc::nfds_t, within) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(polled.map(|polled| polled.revents != 0))
    }

    fn drain(file: Option<&File>) {
        let mut read = [0; 16 * 1024];
        while file.is_some_and(|mut file| matches!(file.read(&mut read), Ok(1..))) {}
    }

    #[cfg(test)]
    mod tests {
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixDatagram;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        use super::*;

        const DEADLINE: Duration = Duration::from_secs(120);

        fn source() -> (UnixDatagram, Option<File>) {
            let (speaks, hears) = UnixDatagram::pair().unwrap();
            hears.set_nonblocking(true).unwrap();
            (speaks, Some(File::from(OwnedFd::from(hears))))
        }

        #[test]
        fn a_resume_and_another_route_are_told_and_other_network_news_is_not() {
            let (clock, clock_source) = source();
            let (network, network_source) = source();
            let route = Arc::new(AtomicU32::new(1));
            let (tells, told) = mpsc::channel();
            let (asks, asked) = mpsc::channel();
            let watching = Changes {
                clock: clock_source,
                network: network_source,
                routes: Box::new({
                    let route = Arc::clone(&route);
                    move || {
                        let now = route.load(Ordering::SeqCst);
                        asks.send(()).unwrap();
                        now
                    }
                }),
                changed: Box::new(move || tells.send(()).unwrap()),
            }
            .watch()
            .unwrap();
            asked.recv_timeout(DEADLINE).unwrap();

            clock.send(b"resumed").unwrap();
            told.recv_timeout(DEADLINE).unwrap();

            network.send(b"same route").unwrap();
            asked.recv_timeout(DEADLINE).unwrap();
            route.store(2, Ordering::SeqCst);
            network.send(b"other route").unwrap();
            told.recv_timeout(DEADLINE).unwrap();

            drop(watching);
            assert_eq!(told.try_iter().count(), 0);
        }
    }
}

#[cfg(any(target_os = "linux", test))]
mod routes {
    use std::collections::BTreeSet;
    use std::io::{self, Read, Write};

    /// Values of `linux/netlink.h` and `linux/rtnetlink.h`.
    const NLMSG_ERROR: u16 = 2;
    const NLMSG_DONE: u16 = 3;
    const RTM_GETROUTE: u16 = 26;
    const NLM_F_REQUEST_DUMP: u16 = 0x301;
    const RTM_F_CLONED: u32 = 0x200;
    const RT_TABLE_LOCAL: u8 = 255;
    const RTPROT_KERNEL: u8 = 2;
    const RTN_MULTICAST: u8 = 5;
    const RTA_DST: u16 = 1;
    const RTA_OIF: u16 = 4;
    const RTA_CACHEINFO: u16 = 12;
    const MESSAGE_HEADER: usize = 16;
    const ROUTE_HEADER: usize = 12;
    const ROUTE_FLAGS: usize = 8;

    /// `Documentation/userspace-api/netlink/intro.rst` of Linux advises 32 KiB for a dump.
    const ANSWER: usize = 32 * 1024;

    type Route = Vec<u8>;

    pub(super) fn routes(
        mut kernel: impl Read + Write,
        is_bridge: impl Fn(u32) -> bool,
    ) -> io::Result<BTreeSet<Route>> {
        kernel.write_all(&every_route())?;
        let mut routes = BTreeSet::new();
        let mut answer = vec![0; ANSWER];
        loop {
            let length = kernel.read(&mut answer)?;
            let mut messages = &answer[..length];
            if messages.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            while !messages.is_empty() {
                let (kind, body) = message(messages).ok_or(io::ErrorKind::InvalidData)?;
                match kind {
                    NLMSG_DONE => return Ok(routes),
                    NLMSG_ERROR => {
                        let error = number(body, 0).ok_or(io::ErrorKind::InvalidData)?;
                        return Err(io::Error::from_raw_os_error(-error.cast_signed()));
                    }
                    _ => routes.extend(way_out(body, &is_bridge)),
                }
                messages = after(messages, MESSAGE_HEADER + body.len());
            }
        }
    }

    fn every_route() -> Vec<u8> {
        let length = (MESSAGE_HEADER + ROUTE_HEADER) as u32;
        let mut request = length.to_ne_bytes().to_vec();
        request.extend(RTM_GETROUTE.to_ne_bytes());
        request.extend(NLM_F_REQUEST_DUMP.to_ne_bytes());
        request.resize(MESSAGE_HEADER + ROUTE_HEADER, 0);
        request
    }

    fn way_out(body: &[u8], is_bridge: impl Fn(u32) -> bool) -> Option<Route> {
        let &[family, _, _, _, table, protocol, _, kind] = body.first_chunk()?;
        let is_cached = number(body, ROUTE_FLAGS)? & RTM_F_CLONED != 0;
        if table == RT_TABLE_LOCAL || kind == RTN_MULTICAST || is_cached {
            return None;
        }
        let mut route = body[..ROUTE_FLAGS].to_vec();
        let mut attributes = body.get(ROUTE_HEADER..)?;
        while let Some((kind, value)) = attribute(attributes) {
            let is_link_local =
                libc::c_int::from(family) == libc::AF_INET6 && value.starts_with(&[0xfe, 0x80]);
            let is_own_bridge =
                || protocol == RTPROT_KERNEL && number(value, 0).is_some_and(&is_bridge);
            if kind == RTA_DST && is_link_local || kind == RTA_OIF && is_own_bridge() {
                return None;
            }
            if kind != RTA_CACHEINFO {
                route.extend(kind.to_ne_bytes());
                route.extend(value);
            }
            attributes = after(attributes, 4 + value.len());
        }
        Some(route)
    }

    fn message(bytes: &[u8]) -> Option<(u16, &[u8])> {
        let length = number(bytes, 0)? as usize;
        let kind = u16::from_ne_bytes(*bytes.get(4..)?.first_chunk()?);
        Some((kind, bytes.get(MESSAGE_HEADER..length)?))
    }

    fn attribute(bytes: &[u8]) -> Option<(u16, &[u8])> {
        let length = u16::from_ne_bytes(*bytes.first_chunk()?) as usize;
        let kind = u16::from_ne_bytes(*bytes.get(2..)?.first_chunk()?);
        Some((kind, bytes.get(4..length)?))
    }

    fn after(bytes: &[u8], length: usize) -> &[u8] {
        bytes.get(length.next_multiple_of(4)..).unwrap_or_default()
    }

    fn number(bytes: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_ne_bytes(*bytes.get(at..)?.first_chunk()?))
    }

    #[cfg(test)]
    mod tests {
        use std::collections::VecDeque;
        use std::fs::File;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixDatagram;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        use super::super::changes::Changes;
        use super::*;

        const DEADLINE: Duration = Duration::from_secs(120);

        const RTM_NEWROUTE: u16 = 24;
        const RTA_GATEWAY: u16 = 5;
        const RTPROT_STATIC: u8 = 4;
        const TABLE_MAIN: u8 = 254;
        const TABLE_OF_A_VPN: u8 = 52;
        const UPLINK: u32 = 2;
        const TUNNEL: u32 = 7;
        const BRIDGE: u32 = 9;

        struct Kernel(VecDeque<Vec<u8>>);

        impl Write for Kernel {
            fn write(&mut self, request: &[u8]) -> io::Result<usize> {
                assert_eq!(message(request).unwrap().0, RTM_GETROUTE);
                Ok(request.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl Read for Kernel {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let answer = self.0.pop_front().unwrap_or_default();
                buffer[..answer.len()].copy_from_slice(&answer);
                Ok(answer.len())
            }
        }

        fn told(kind: u16, body: &[u8]) -> Vec<u8> {
            let mut message = ((MESSAGE_HEADER + body.len()) as u32)
                .to_ne_bytes()
                .to_vec();
            message.extend(kind.to_ne_bytes());
            message.resize(MESSAGE_HEADER, 0);
            message.extend(body);
            message.resize(message.len().next_multiple_of(4), 0);
            message
        }

        struct Entry {
            family: u8,
            table: u8,
            protocol: u8,
            flags: u32,
            attributes: Vec<(u16, Vec<u8>)>,
        }

        impl Entry {
            fn new(family: i32, to: &[u8], device: u32) -> Self {
                Self {
                    family: family as u8,
                    table: TABLE_MAIN,
                    protocol: RTPROT_STATIC,
                    flags: 0,
                    attributes: vec![
                        (RTA_DST, to.to_vec()),
                        (RTA_OIF, device.to_ne_bytes().to_vec()),
                    ],
                }
            }

            fn with(mut self, kind: u16, value: &[u8]) -> Self {
                self.attributes.push((kind, value.to_vec()));
                self
            }

            fn message(&self) -> Vec<u8> {
                let mut body = vec![self.family, 16, 0, 0, self.table, self.protocol, 0, 1];
                body.extend(self.flags.to_ne_bytes());
                for (kind, value) in &self.attributes {
                    body.extend((4 + value.len() as u16).to_ne_bytes());
                    body.extend(kind.to_ne_bytes());
                    body.extend(value);
                    body.resize(body.len().next_multiple_of(4), 0);
                }
                told(RTM_NEWROUTE, &body)
            }
        }

        fn seen(entries: &[Entry]) -> BTreeSet<Route> {
            let mut answers: VecDeque<_> = entries.iter().map(Entry::message).collect();
            answers.push_back(told(NLMSG_DONE, &[0; 4]));
            routes(Kernel(answers), |device| device == BRIDGE).unwrap()
        }

        fn uplink() -> Entry {
            Entry::new(libc::AF_INET, &[], UPLINK).with(RTA_GATEWAY, &[192, 168, 1, 1])
        }

        fn to_the_hub(device: u32) -> Entry {
            Entry::new(libc::AF_INET, &[10, 20, 0, 0], device)
        }

        #[test]
        fn a_vpn_that_carries_only_the_hub_is_told_while_the_uplink_stays() {
            let (speaks, hears) = UnixDatagram::pair().unwrap();
            hears.set_nonblocking(true).unwrap();
            let (looks, looked) = mpsc::channel();
            let (tells, told) = mpsc::channel();
            let vpn_is_up = Arc::new(AtomicBool::new(false));
            let watching = Changes {
                clock: None,
                network: Some(File::from(OwnedFd::from(hears))),
                routes: Box::new({
                    let vpn_is_up = Arc::clone(&vpn_is_up);
                    move || {
                        let mut entries = vec![uplink()];
                        if vpn_is_up.load(Ordering::SeqCst) {
                            entries.push(to_the_hub(TUNNEL));
                        }
                        let _ = looks.send(());
                        seen(&entries)
                    }
                }),
                changed: Box::new(move || tells.send(()).unwrap()),
            }
            .watch()
            .unwrap();
            looked.recv_timeout(DEADLINE).unwrap();

            vpn_is_up.store(true, Ordering::SeqCst);
            speaks.send(b"new route").unwrap();
            told.recv_timeout(DEADLINE).unwrap();
            drop(watching);
        }

        #[test]
        fn a_route_to_the_hub_alone_counts_when_it_comes_changes_and_goes() {
            let without = seen(&[uplink()]);
            let with = seen(&[uplink(), to_the_hub(TUNNEL)]);
            let elsewhere = seen(&[uplink(), to_the_hub(UPLINK)]);

            assert_eq!(without.len(), 1);
            assert_ne!(without, with);
            assert_ne!(with, elsewhere);
        }

        #[test]
        fn a_route_in_the_table_of_a_vpn_or_to_its_own_subnet_counts() {
            for entry in [
                Entry {
                    table: TABLE_OF_A_VPN,
                    ..to_the_hub(TUNNEL)
                },
                Entry {
                    protocol: RTPROT_KERNEL,
                    ..to_the_hub(TUNNEL)
                },
            ] {
                assert_eq!(seen(&[uplink(), entry]).len(), 2);
            }
        }

        #[test]
        fn news_that_leaves_the_ways_out_alone_does_not_count() {
            let link_local = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            for entry in [
                Entry {
                    table: RT_TABLE_LOCAL,
                    ..to_the_hub(TUNNEL)
                },
                Entry {
                    flags: RTM_F_CLONED,
                    ..to_the_hub(TUNNEL)
                },
                Entry {
                    protocol: RTPROT_KERNEL,
                    ..to_the_hub(BRIDGE)
                },
                Entry::new(libc::AF_INET6, &link_local, TUNNEL),
            ] {
                assert_eq!(seen(&[entry, uplink()]), seen(&[uplink()]));
            }
            let expires_in = |seconds| uplink().with(RTA_CACHEINFO, &[seconds; 32]);
            assert_eq!(seen(&[expires_in(9)]), seen(&[expires_in(8)]));
        }

        #[test]
        fn several_routes_in_one_answer_are_all_read_in_any_order() {
            let answer = |entries: [Entry; 2]| {
                let mut answer = entries.map(|entry| entry.message()).concat();
                answer.extend(told(NLMSG_DONE, &[0; 4]));
                routes(Kernel([answer].into()), |_| false).unwrap()
            };

            let one_way = answer([uplink(), to_the_hub(TUNNEL)]);
            assert_eq!(one_way.len(), 2);
            assert_eq!(one_way, answer([to_the_hub(TUNNEL), uplink()]));
        }

        #[test]
        fn a_refusal_and_an_answer_cut_short_are_errors() {
            let refused = told(NLMSG_ERROR, &(-libc::EPERM).to_ne_bytes());
            let error = routes(Kernel([refused].into()), |_| false).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::EPERM));

            let cut = uplink().message()[..20].to_vec();
            assert!(routes(Kernel([cut].into()), |_| false).is_err());
            assert!(routes(Kernel([].into()), |_| false).is_err());
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeSet;
    use std::ffi::{CStr, OsStr};
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::changes::{Changes, Watching};

    pub(in crate::app) struct SystemWatch {
        _watching: Option<Watching>,
    }

    impl SystemWatch {
        pub(in crate::app::remote_host) fn new(changed: Box<dyn Fn() + Send>) -> Self {
            let watching = Changes {
                clock: or_warn(clock()),
                network: or_warn(network()),
                routes: Box::new(|| or_warn(routes())),
                changed,
            }
            .watch();
            Self {
                _watching: or_warn(watching),
            }
        }
    }

    fn or_warn<T>(result: io::Result<T>) -> Option<T> {
        result
            .inspect_err(|error| log::warn!("system watch: {error}"))
            .ok()
    }

    fn routes() -> io::Result<BTreeSet<Vec<u8>>> {
        super::routes::routes(netlink(0)?, is_bridge)
    }

    /// `net/bridge/br_sysfs_br.c` gives each bridge device a directory of this name.
    fn is_bridge(device: u32) -> bool {
        let mut name = [0; libc::IF_NAMESIZE];
        // SAFETY: `name` has the IF_NAMESIZE bytes that if_indextoname(3) may write.
        if unsafe { libc::if_indextoname(device, name.as_mut_ptr()) }.is_null() {
            return false;
        }
        // SAFETY: if_indextoname succeeded, so `name` holds a terminated string.
        let name = unsafe { CStr::from_ptr(name.as_ptr()) };
        Path::new("/sys/class/net")
            .join(OsStr::from_bytes(name.to_bytes()))
            .join("bridge")
            .exists()
    }

    fn owned(fd: RawFd) -> io::Result<File> {
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the caller just made `fd` and hands it over.
        Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// timerfd_create(2): with `TFD_TIMER_CANCEL_ON_SET` the timer becomes readable
    /// when the realtime clock jumps, which it does on resume from suspend.
    fn clock() -> io::Result<File> {
        let flags = libc::TFD_NONBLOCK | libc::TFD_CLOEXEC;
        // SAFETY: timerfd_create takes no pointers.
        let timer = owned(unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, flags) })?;
        let never = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: libc::time_t::MAX,
                tv_nsec: 0,
            },
        };
        let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
        // SAFETY: `never` outlives the call, and the old value may be null.
        let set = unsafe {
            libc::timerfd_settime(timer.as_raw_fd(), flags, &never, std::ptr::null_mut())
        };
        if set < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(timer)
    }

    fn netlink(flags: libc::c_int) -> io::Result<File> {
        let kind = libc::SOCK_RAW | libc::SOCK_CLOEXEC | flags;
        // SAFETY: socket takes no pointers.
        owned(unsafe { libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_ROUTE) })
    }

    /// rtnetlink(7) sends these groups a message for each change of a link, an address
    /// or a route. The kernel drops the IPv4 routes of a link that goes away without
    /// a message of their own.
    fn network() -> io::Result<File> {
        let socket = netlink(libc::SOCK_NONBLOCK)?;
        // SAFETY: all fields of sockaddr_nl may be zero.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = (libc::RTMGRP_LINK
            | libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV6_ROUTE) as u32;
        let length = std::mem::size_of_val(&address) as libc::socklen_t;
        // SAFETY: `address` is a sockaddr_nl of `length` bytes that outlives the call.
        let bound = unsafe { libc::bind(socket.as_raw_fd(), (&raw const address).cast(), length) };
        if bound < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_kernel_offers_both_sources_and_a_watch_on_them_ends() {
            clock().unwrap();
            network().unwrap();
            routes().unwrap();
            let watch = SystemWatch::new(Box::new(|| {}));
            assert!(watch._watching.is_some());
        }
    }
}
