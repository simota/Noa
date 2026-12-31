pub(super) trait SleepBlocker {
    fn set_blocked(&mut self, blocked: bool);
}

#[cfg(target_os = "macos")]
pub(super) use macos::IdleSleepAssertion;
#[cfg(target_os = "macos")]
pub(in crate::app) use macos::SystemWatch;
#[cfg(not(target_os = "macos"))]
pub(super) use other::IdleSleepAssertion;
#[cfg(not(target_os = "macos"))]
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

    pub(in crate::app) struct SystemWatch;

    impl SystemWatch {
        pub(in crate::app::remote_host) fn new(_changed: Box<dyn Fn()>) -> Self {
            Self
        }
    }
}
