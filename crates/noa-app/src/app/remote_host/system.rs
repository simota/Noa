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

    pub(super) struct Changes<Route> {
        pub(super) clock: Option<File>,
        pub(super) network: Option<File>,
        pub(super) route: Box<dyn Fn() -> Route + Send>,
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

    impl<Route: PartialEq + 'static> Changes<Route> {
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
            let mut known = (self.route)();
            loop {
                let ready = wait([
                    ended.as_raw_fd(),
                    self.clock.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                    self.network.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                ]);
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
                    drain(self.network.as_ref());
                    let route = (self.route)();
                    has_moved = route != known;
                    known = route;
                }
                if clock_was_set || has_moved {
                    (self.changed)();
                }
            }
        }
    }

    fn wait(files: [RawFd; 3]) -> io::Result<[bool; 3]> {
        let mut polled = files.map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `polled` holds three entries, and poll(2) skips a negative descriptor.
        if unsafe { libc::poll(polled.as_mut_ptr(), 3, -1) } < 0 {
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
                route: Box::new({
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

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::File;
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

    use super::changes::{Changes, Watching};

    /// RFC 5737 and RFC 3849 reserve these for documentation. Connecting a UDP
    /// socket sends nothing and lets the kernel choose the route.
    const OUTSIDE: [IpAddr; 2] = [
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
    ];

    pub(in crate::app) struct SystemWatch {
        _watching: Option<Watching>,
    }

    impl SystemWatch {
        pub(in crate::app::remote_host) fn new(changed: Box<dyn Fn() + Send>) -> Self {
            let watching = Changes {
                clock: or_warn(clock()),
                network: or_warn(network()),
                route: Box::new(|| OUTSIDE.map(source_address)),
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

    fn source_address(outside: IpAddr) -> Option<IpAddr> {
        let any: IpAddr = match outside {
            IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let socket = UdpSocket::bind((any, 0)).ok()?;
        socket.connect((outside, 9)).ok()?;
        Some(socket.local_addr().ok()?.ip())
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

    /// rtnetlink(7) sends these groups a message for each change of an address or a route.
    fn network() -> io::Result<File> {
        let kind = libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
        // SAFETY: socket takes no pointers.
        let socket = owned(unsafe { libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_ROUTE) })?;
        // SAFETY: all fields of sockaddr_nl may be zero.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = (libc::RTMGRP_IPV4_IFADDR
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
            let watch = SystemWatch::new(Box::new(|| {}));
            assert!(watch._watching.is_some());
        }
    }
}
