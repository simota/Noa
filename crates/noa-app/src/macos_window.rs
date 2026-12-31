//! macOS NSWindow tweaks for the quick terminal, applied via `objc2` message
//! sends against winit's live `NSWindow` (same handle-extraction pattern as
//! `macos_blur`).
//!
//! winit can't create a true `NSPanel`, so the quick terminal is an
//! `NSWindow` nudged to behave like one: it floats above normal windows,
//! joins every Space (so the hotkey drops it in wherever you are, including
//! over a fullscreen app), and doesn't steal the "main window" role. A no-op
//! on every non-macOS platform.

use winit::window::Window;

/// Make `window` behave like a floating, all-Spaces quick-terminal panel.
/// Called once, right after the quick-terminal window is created.
pub(crate) fn configure_quick_terminal_window(window: &Window) {
    apply(window);
}

/// Bring the quick-terminal window to the front and make it key. `Window::focus_window`
/// alone can be too weak when the global hotkey fires while Noa is not active.
pub(crate) fn show_quick_terminal_window(window: &Window) {
    show_quick_terminal_window_impl(window);
}

/// Restore first responder to winit's content `NSView`. AppKit's native-tab
/// teardown moves first responder off the text-input view, so `KeyboardInput`
/// stops arriving even though the window is already key — `focus_window`
/// (`makeKeyAndOrderFront:`) can't fix that on an already-key window. This
/// re-targets first responder at the content view directly.
pub(crate) fn focus_content_view(window: &Window) {
    focus_content_view_impl(window);
}

/// Commit a just-shown window to the screen immediately: draw any dirty
/// views (`displayIfNeeded`) and flush the pending window-server transaction
/// (`CATransaction flush`). Startup W1: the first window is shown from inside
/// the `resumed` callback, long before the event loop turns and AppKit would
/// flush the implicit transaction — without this the on-screen moment lags
/// `set_visible(true)` by the rest of the (font-join + renderer + pty)
/// bring-up. A no-op off macOS and when the lookups fail.
#[allow(unused_variables)]
pub(crate) fn commit_window_display(window: &Window) {
    #[cfg(target_os = "macos")]
    {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        // SAFETY: main-thread-only winit callback; the NSWindow is live and
        // owned by winit; `CATransaction` is resolved at runtime from the
        // already-loaded QuartzCore. Pointers are nil-checked.
        unsafe {
            if let Ok(handle) = window.window_handle()
                && let RawWindowHandle::AppKit(appkit) = handle.as_raw()
            {
                let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
                let ns_window: *mut AnyObject = msg_send![ns_view, window];
                if !ns_window.is_null() {
                    let _: () = msg_send![ns_window, displayIfNeeded];
                }
            }
            if let Some(transaction) = AnyClass::get(c"CATransaction") {
                let _: () = msg_send![transaction, flush];
            }
        }
    }
}

/// Re-enable the 1 s timeout of `-[CAMetalLayer nextDrawable]` on the Metal
/// layer wgpu renders `window` into. wgpu-hal sets `allowsNextDrawableTimeout`
/// to NO on every `Surface::configure` and ignores the acquire timeout, so
/// when Core Animation holds on to both drawables (a window that stopped
/// being composited) `get_current_texture` blocks the main thread forever and
/// the whole app hangs. With the timeout it returns `SurfaceError::Timeout`
/// after a second instead.
///
/// Also keeps wgpu-hal (29+) from refusing a drawable for a window AppKit
/// does not report as visible (`CurrentSurfaceTexture::Occluded`): Noa paints
/// a window *before* showing it (startup pre-paint, quick terminal reveal) and
/// already skips occluded windows itself. wgpu-hal reads the window through
/// the delegate of the nearest layer that has one, so the Metal sublayer gets
/// a delegate whose `window` is nil; the timeout above still bounds the wait.
///
/// Must follow every `configure` of the surface. A no-op off macOS and when
/// the lookups fail.
#[allow(unused_variables)]
pub(crate) fn prepare_metal_layers(window: &Window) {
    #[cfg(target_os = "macos")]
    {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Some(metal_layer_class) = AnyClass::get(c"CAMetalLayer") else {
            return;
        };
        // SAFETY: main (window-owning) thread; the NSView and its layers are
        // live and owned by winit/wgpu; every pointer is nil-checked, and
        // `setAllowsNextDrawableTimeout:` is only sent to `CAMetalLayer`s.
        unsafe {
            let Ok(handle) = window.window_handle() else {
                return;
            };
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                return;
            };
            let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
            let root: *mut AnyObject = msg_send![ns_view, layer];
            if root.is_null() {
                return;
            }
            // wgpu renders into the root layer when it already is a
            // CAMetalLayer, otherwise into a CAMetalLayer sublayer it adds.
            let allow = |layer: *mut AnyObject| {
                let is_metal: bool = msg_send![layer, isKindOfClass: metal_layer_class];
                if is_metal {
                    let _: () = msg_send![layer, setAllowsNextDrawableTimeout: true];
                }
            };
            allow(root);
            let sublayers: *mut AnyObject = msg_send![root, sublayers];
            if sublayers.is_null() {
                return;
            }
            let count: usize = msg_send![sublayers, count];
            for index in 0..count {
                let layer: *mut AnyObject = msg_send![sublayers, objectAtIndex: index];
                allow(layer);
                // Only the sublayer: the root layer's delegate is the NSView.
                let is_metal: bool = msg_send![layer, isKindOfClass: metal_layer_class];
                let delegate: *mut AnyObject = msg_send![layer, delegate];
                if is_metal && delegate.is_null() {
                    let _: () = msg_send![layer, setDelegate: windowless_layer_delegate()];
                }
            }
        }
    }
}

/// The delegate [`prepare_metal_layers`] gives wgpu's Metal sublayer: its
/// `window` is nil, and it implements no `CALayerDelegate` method, so the
/// layer behaves as it does with no delegate. One leaked instance, because a
/// layer does not retain its delegate.
#[cfg(target_os = "macos")]
fn windowless_layer_delegate() -> *mut objc2::runtime::AnyObject {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{ClassType, define_class, msg_send};
    use std::sync::OnceLock;

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; the class has no
        // state and its one method touches nothing.
        #[unsafe(super(NSObject))]
        #[name = "NoaWindowlessLayerDelegate"]
        struct WindowlessLayerDelegate;

        impl WindowlessLayerDelegate {
            #[unsafe(method(window))]
            fn window(&self) -> *mut AnyObject {
                std::ptr::null_mut()
            }
        }
    );

    static DELEGATE: OnceLock<usize> = OnceLock::new();
    *DELEGATE.get_or_init(|| {
        // SAFETY: plain `+new` on an NSObject subclass with no ivars.
        let delegate: Retained<WindowlessLayerDelegate> =
            unsafe { msg_send![WindowlessLayerDelegate::class(), new] };
        Retained::into_raw(delegate) as usize
    }) as *mut AnyObject
}

/// Push `title` onto the window's `NSWindowTab` so its tab-bar button repaints.
/// AppKit caches a tab button's label from the window title at layout time, so
/// a plain `NSWindow setTitle:` leaves an already-laid-out button frozen at its
/// first title (the spawn-inherited cwd) even as the titlebar tracks later cds
/// live — reading as "another tab's title". Setting `NSWindowTab.title` is the
/// authoritative per-button update; because the caller always passes the
/// current resolved title, no separate clearing is needed. A no-op off macOS
/// and when the lookups fail (`tab` can be nil on an untabbed window).
#[allow(unused_variables)]
pub(crate) fn set_native_tab_title(window: &Window, title: &str) {
    #[cfg(target_os = "macos")]
    {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use objc2_foundation::NSString;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        // SAFETY: called from `refresh_window_title` on winit's main
        // (window-owning) thread; the NSWindow is live and owned by winit;
        // every pointer is nil-checked. The `NSString` is autoreleased by objc2.
        unsafe {
            let Ok(handle) = window.window_handle() else {
                return;
            };
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                return;
            };
            let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
            let ns_window: *mut AnyObject = msg_send![ns_view, window];
            if ns_window.is_null() {
                return;
            }
            let tab: *mut AnyObject = msg_send![ns_window, tab];
            if tab.is_null() {
                return;
            }
            let ns_title = NSString::from_str(title);
            let _: () = msg_send![tab, setTitle: &*ns_title];
        }
    }
}

/// Move `window` out of its native tab group into a window of its own
/// (AppKit's `moveTabToNewWindow:`, what Ghostty's macOS app calls), retagged
/// with `tabbing_identifier` first so tabs opened from it later join the new
/// window, not the old one. Returns `false` when the NSWindow can't be
/// reached.
#[cfg(target_os = "macos")]
pub(crate) fn move_tab_to_new_window(window: &Window, tabbing_identifier: &str) -> bool {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // SAFETY: main (window-owning) thread, from command dispatch; the
    // NSWindow is live and owned by winit; every pointer is nil-checked. The
    // `NSString` is autoreleased by objc2.
    unsafe {
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return false;
        };
        let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return false;
        }
        let identifier = NSString::from_str(tabbing_identifier);
        let _: () = msg_send![ns_window, setTabbingIdentifier: &*identifier];
        let _: () = msg_send![ns_window, moveTabToNewWindow: std::ptr::null::<AnyObject>()];
        true
    }
}

/// `window`'s place in its native tab group: its index and the group's tab
/// count. A window with no tab group is the only tab of its window.
#[cfg(target_os = "macos")]
pub(crate) fn native_tab_position(window: &Window) -> Option<(usize, usize)> {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    let ns_window = ns_window_of(window)?;
    // SAFETY: main (window-owning) thread; the NSWindow is live and owned by
    // winit; every returned object is nil-checked and only compared.
    unsafe {
        let tab_group: *mut AnyObject = msg_send![ns_window, tabGroup];
        if tab_group.is_null() {
            return Some((0, 1));
        }
        let windows: *mut AnyObject = msg_send![tab_group, windows];
        if windows.is_null() {
            return None;
        }
        let count: usize = msg_send![windows, count];
        (0..count)
            .find(|&index| {
                let candidate: *mut AnyObject = msg_send![windows, objectAtIndex: index];
                candidate == ns_window
            })
            .map(|index| (index, count))
    }
}

/// Move `window` to `index` in its native tab group, as Ghostty's macOS
/// `move_tab` does: take the tab out of the group, add it back beside the
/// tab now at `index` (after it when moving right, before it when moving
/// left), and keep it key. Returns `false` when nothing moved.
#[cfg(target_os = "macos")]
pub(crate) fn move_native_tab(window: &Window, index: usize) -> bool {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    let Some(ns_window) = ns_window_of(window) else {
        return false;
    };
    let Some((from, count)) = native_tab_position(window) else {
        return false;
    };
    if index == from || index >= count {
        return false;
    }
    // SAFETY: main thread, from command dispatch; the NSWindow is live and
    // owned by winit; the tab group and the target are nil-checked.
    unsafe {
        let tab_group: *mut AnyObject = msg_send![ns_window, tabGroup];
        if tab_group.is_null() {
            return false;
        }
        let windows: *mut AnyObject = msg_send![tab_group, windows];
        if windows.is_null() {
            return false;
        }
        let target: *mut AnyObject = msg_send![windows, objectAtIndex: index];
        if target.is_null() {
            return false;
        }
        // NSWindowOrderingMode: NSWindowAbove (1) puts the tab after the
        // target, NSWindowBelow (-1) before it.
        let ordered: isize = if index > from { 1 } else { -1 };
        let _: () = msg_send![objc2::class!(NSAnimationContext), beginGrouping];
        let context: *mut AnyObject = msg_send![objc2::class!(NSAnimationContext), currentContext];
        if !context.is_null() {
            let _: () = msg_send![context, setDuration: 0.0f64];
        }
        let _: () = msg_send![tab_group, removeWindow: ns_window];
        let _: () = msg_send![target, addTabbedWindow: ns_window, ordered: ordered];
        let _: () = msg_send![ns_window, makeKeyWindow];
        let _: () = msg_send![objc2::class!(NSAnimationContext), endGrouping];
    }
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn place_unselected_native_tab(tab: &Window, beside: &Window, after: bool) -> bool {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    let (Some(ns_tab), Some(ns_beside)) = (ns_window_of(tab), ns_window_of(beside)) else {
        return false;
    };
    // SAFETY: main (window-owning) thread; both NSWindows are live and owned
    // by winit; the tab groups are nil-checked and only compared or messaged.
    unsafe {
        let tab_group: *mut AnyObject = msg_send![ns_tab, tabGroup];
        let beside_group: *mut AnyObject = msg_send![ns_beside, tabGroup];
        if !tab_group.is_null() && tab_group == beside_group {
            let _: () = msg_send![tab_group, removeWindow: ns_tab];
        }
        // NSWindowOrderingMode: NSWindowAbove (1) or NSWindowBelow (-1).
        let ordered: isize = if after { 1 } else { -1 };
        let _: () = msg_send![ns_beside, addTabbedWindow: ns_tab, ordered: ordered];
    }
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn move_tab_to_new_window_behind(window: &Window, tabbing_identifier: &str) -> bool {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;

    let Some(ns_window) = ns_window_of(window) else {
        return false;
    };
    // SAFETY: main (window-owning) thread; the NSWindow is live and owned by
    // winit; the tab group and the key window are nil-checked, and the key
    // window outlives this call, which closes no window.
    unsafe {
        let tab_group: *mut AnyObject = msg_send![ns_window, tabGroup];
        if tab_group.is_null() {
            return false;
        }
        let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
        let key: *mut AnyObject = msg_send![app, keyWindow];
        let identifier = NSString::from_str(tabbing_identifier);
        let _: () = msg_send![ns_window, setTabbingIdentifier: &*identifier];
        let _: () = msg_send![tab_group, removeWindow: ns_window];
        let _: () = msg_send![ns_window, orderBack: std::ptr::null::<AnyObject>()];
        let now_key: *mut AnyObject = msg_send![app, keyWindow];
        if !key.is_null() && now_key != key {
            let _: () = msg_send![key, makeKeyWindow];
        }
    }
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn hand_keyboard_over_in_place(from: &Window, to: &Window) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    let (Some(ns_from), Some(ns_to)) = (ns_window_of(from), ns_window_of(to)) else {
        return;
    };
    // SAFETY: main (window-owning) thread; both NSWindows are live and owned
    // by winit; the tab group is nil-checked, and the key window is only
    // compared.
    unsafe {
        let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
        let key: *mut AnyObject = msg_send![app, keyWindow];
        let had_keyboard = key.is_null() || key == ns_from || key == ns_to;
        let tab_group: *mut AnyObject = msg_send![ns_to, tabGroup];
        if !tab_group.is_null() {
            let selected: *mut AnyObject = msg_send![tab_group, selectedWindow];
            if selected != ns_to {
                let _: () = msg_send![tab_group, setSelectedWindow: ns_to];
            }
        }
        if !had_keyboard {
            return;
        }
        let _: () = msg_send![ns_to, makeKeyWindow];
    }
    focus_content_view(to);
}

pub(crate) fn show_behind(window: &Window) {
    #[cfg(target_os = "macos")]
    if let Some(ns_window) = ns_window_of(window) {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;

        // SAFETY: main (window-owning) thread; the NSWindow is live and owned
        // by winit.
        unsafe {
            let _: () = msg_send![ns_window, orderBack: std::ptr::null::<AnyObject>()];
        }
        return;
    }
    #[cfg(target_os = "macos")]
    window.set_visible(true);
    #[cfg(not(target_os = "macos"))]
    crate::x11_window::show_behind(window);
}

/// Keep `window` out of every native tab group for good
/// (`NSWindowTabbingModeDisallowed`): AppKit neither tabs it automatically
/// nor merges it into another window. Its tab bar could not be hidden once it
/// joined one.
#[cfg(target_os = "macos")]
pub(crate) fn disallow_tabbing(window: &Window) {
    use objc2::msg_send;

    /// `NSWindowTabbingModeDisallowed`.
    const TABBING_MODE_DISALLOWED: isize = 2;
    let Some(ns_window) = ns_window_of(window) else {
        return;
    };
    // SAFETY: main (window-owning) thread, right after winit created the
    // window; the NSWindow is live and owned by winit.
    unsafe {
        let _: () = msg_send![ns_window, setTabbingMode: TABBING_MODE_DISALLOWED];
    }
}

/// The live NSWindow behind `window`, if it can be reached.
#[cfg(target_os = "macos")]
fn ns_window_of(window: &Window) -> Option<*mut objc2::runtime::AnyObject> {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: main (window-owning) thread; the NSView is live and owned by
    // winit.
    let ns_window: *mut AnyObject = unsafe { msg_send![ns_view, window] };
    (!ns_window.is_null()).then_some(ns_window)
}

/// Make `window` key and order it front *within* the app, without activating
/// the app (agent-automation ASSUME-6: a scripted `new window`/`new tab` must
/// not steal focus from the scripting app). winit's `focus_window` always
/// activates. Falls back to `focus_window` off macOS or when the NSWindow
/// can't be reached.
pub(crate) fn make_key_without_activating(window: &Window) {
    #[cfg(target_os = "macos")]
    {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        // SAFETY: main (window-owning) thread; the NSWindow is live and owned
        // by winit; every pointer is nil-checked before messaging.
        let done = unsafe {
            (|| {
                let handle = window.window_handle().ok()?;
                let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                    return None;
                };
                let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
                let ns_window: *mut AnyObject = msg_send![ns_view, window];
                if ns_window.is_null() {
                    return None;
                }
                let _: () =
                    msg_send![ns_window, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
                Some(())
            })()
        };
        if done.is_some() {
            return;
        }
    }
    window.focus_window();
}

/// Whether `window` is the selected (front) tab of its native tab group. A
/// window with no tab group is trivially selected. `None` when the live
/// NSWindow can't be reached, or on non-macOS platforms.
#[allow(unused_variables)]
pub(crate) fn native_tab_is_selected(window: &Window) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        // SAFETY: called from session capture on winit's main (window-owning)
        // thread; the NSWindow is live and owned by winit; every pointer is
        // nil-checked and only compared, never dereferenced beyond messaging.
        unsafe {
            let handle = window.window_handle().ok()?;
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                return None;
            };
            let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
            let ns_window: *mut AnyObject = msg_send![ns_view, window];
            if ns_window.is_null() {
                return None;
            }
            let tab_group: *mut AnyObject = msg_send![ns_window, tabGroup];
            if tab_group.is_null() {
                return Some(true);
            }
            let selected: *mut AnyObject = msg_send![tab_group, selectedWindow];
            Some(selected == ns_window)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Toggle AppKit's native fullscreen Space for a normal terminal window.
/// Returns `false` only when the live NSWindow cannot be reached.
pub(crate) fn toggle_native_fullscreen(window: &Window) -> bool {
    toggle_native_fullscreen_impl(window)
}

/// Move `new_window` immediately after `anchor_window` in their native AppKit
/// tab group. Returns `true` only when the resulting native order is verified.
pub(crate) fn insert_tab_after(anchor_window: &Window, new_window: &Window) -> bool {
    insert_tab_after_impl(anchor_window, new_window)
}

#[cfg(target_os = "macos")]
fn insert_tab_after_impl(anchor_window: &Window, new_window: &Window) -> bool {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(anchor_handle) = anchor_window.window_handle() else {
        return false;
    };
    let RawWindowHandle::AppKit(anchor_appkit) = anchor_handle.as_raw() else {
        return false;
    };
    let Ok(new_handle) = new_window.window_handle() else {
        return false;
    };
    let RawWindowHandle::AppKit(new_appkit) = new_handle.as_raw() else {
        return false;
    };
    let anchor_view = anchor_appkit.ns_view.as_ptr().cast::<AnyObject>();
    let new_view = new_appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: tab creation runs on winit's main (window-owning) thread. Both
    // NSViews come from live winit window handles, every returned object is
    // nil-checked. An AppKit-created tab can already be appended to the group,
    // so a non-adjacent member is first removed and only then reinserted at a
    // freshly derived anchor-relative index.
    unsafe {
        let anchor: *mut AnyObject = msg_send![anchor_view, window];
        let new: *mut AnyObject = msg_send![new_view, window];
        if anchor.is_null() || new.is_null() {
            return false;
        }
        let tab_group: *mut AnyObject = msg_send![anchor, tabGroup];
        if tab_group.is_null() {
            return false;
        }
        let windows: *mut AnyObject = msg_send![tab_group, windows];
        if windows.is_null() {
            return false;
        }
        let count: usize = msg_send![windows, count];
        let mut anchor_index = None;
        let mut new_index = None;
        for index in 0..count {
            let candidate: *mut AnyObject = msg_send![windows, objectAtIndex: index];
            if candidate == anchor {
                anchor_index = Some(index);
            }
            if candidate == new {
                new_index = Some(index);
            }
        }
        let Some(anchor_index) = anchor_index else {
            return false;
        };
        let target_index = anchor_index + 1;
        if new_index == Some(target_index) {
            return true;
        }

        if new_index.is_some() {
            let _: () = msg_send![tab_group, removeWindow: new];
        }

        // Removing an auto-appended member changes the native indices. Re-read
        // the group and its membership rather than reusing stale positions.
        let tab_group: *mut AnyObject = msg_send![anchor, tabGroup];
        if tab_group.is_null() {
            let ordered: isize = 1;
            let _: () = msg_send![anchor, addTabbedWindow: new, ordered: ordered];
            return false;
        }
        let windows: *mut AnyObject = msg_send![tab_group, windows];
        if windows.is_null() {
            let _: () = msg_send![tab_group, addWindow: new];
            return false;
        }
        let count: usize = msg_send![windows, count];
        let mut anchor_index = None;
        let mut new_index = None;
        for index in 0..count {
            let candidate: *mut AnyObject = msg_send![windows, objectAtIndex: index];
            if candidate == anchor {
                anchor_index = Some(index);
            }
            if candidate == new {
                new_index = Some(index);
            }
        }
        let Some(anchor_index) = anchor_index else {
            let _: () = msg_send![tab_group, addWindow: new];
            return false;
        };
        let target_index = anchor_index + 1;
        if new_index.is_none()
            && let Ok(target_index) = isize::try_from(target_index)
        {
            let _: () = msg_send![tab_group, insertWindow: new, atIndex: target_index];
        }

        let windows: *mut AnyObject = msg_send![tab_group, windows];
        if !windows.is_null() {
            let count: usize = msg_send![windows, count];
            for index in 0..count.saturating_sub(1) {
                let candidate: *mut AnyObject = msg_send![windows, objectAtIndex: index];
                let next: *mut AnyObject = msg_send![windows, objectAtIndex: index + 1];
                if candidate == anchor && next == new {
                    return true;
                }
            }
        }

        // Preserve the established fallback contract: AppKit's default is to
        // append a newly created tab. If the verified move did not take,
        // remove any partial group placement before adding the window back at
        // the native end; the caller appends it to Noa's `window_order` too.
        let windows: *mut AnyObject = msg_send![tab_group, windows];
        if !windows.is_null() {
            let count: usize = msg_send![windows, count];
            for index in 0..count {
                let candidate: *mut AnyObject = msg_send![windows, objectAtIndex: index];
                if candidate == new {
                    let _: () = msg_send![tab_group, removeWindow: new];
                    break;
                }
            }
        }
        let _: () = msg_send![tab_group, addWindow: new];
        false
    }
}

#[cfg(not(target_os = "macos"))]
fn insert_tab_after_impl(_anchor_window: &Window, _new_window: &Window) -> bool {
    false
}

/// Resolves `quick-terminal-screen`'s `mode` to the `CGDirectDisplayID` of the
/// target `NSScreen`, re-resolved fresh on every quick-terminal reveal (never
/// cached) so the hotkey always targets whatever the mode currently points
/// at. `None` when AppKit can't resolve a screen for `mode` (e.g. `mouse`
/// with no screen under the pointer) or off macOS — the caller falls back to
/// its existing anchor-window monitor.
pub(crate) fn quick_terminal_target_display(mode: noa_config::QuickTerminalScreen) -> Option<u32> {
    quick_terminal_target_display_impl(mode)
}

#[cfg(target_os = "macos")]
fn quick_terminal_target_display_impl(mode: noa_config::QuickTerminalScreen) -> Option<u32> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSPoint, NSRect, NSString};

    let screen_class = AnyClass::get(c"NSScreen")?;

    // SAFETY: `NSScreen`/`NSEvent` are live AppKit singletons queried on the
    // main (window-owning) thread; every object pointer is nil-checked
    // before use.
    unsafe {
        let screen: *mut AnyObject = match mode {
            noa_config::QuickTerminalScreen::Main => msg_send![screen_class, mainScreen],
            noa_config::QuickTerminalScreen::MacosMenuBar => {
                let screens: *mut AnyObject = msg_send![screen_class, screens];
                if screens.is_null() {
                    std::ptr::null_mut()
                } else {
                    let count: usize = msg_send![screens, count];
                    if count == 0 {
                        std::ptr::null_mut()
                    } else {
                        msg_send![screens, objectAtIndex: 0_usize]
                    }
                }
            }
            noa_config::QuickTerminalScreen::Mouse => {
                let event_class = AnyClass::get(c"NSEvent")?;
                let point: NSPoint = msg_send![event_class, mouseLocation];
                let screens: *mut AnyObject = msg_send![screen_class, screens];
                let mut found: *mut AnyObject = std::ptr::null_mut();
                if !screens.is_null() {
                    let count: usize = msg_send![screens, count];
                    for i in 0..count {
                        let candidate: *mut AnyObject = msg_send![screens, objectAtIndex: i];
                        if candidate.is_null() {
                            continue;
                        }
                        // `frame` is in AppKit's global bottom-left-origin
                        // coordinate space, same as `mouseLocation`.
                        let frame: NSRect = msg_send![candidate, frame];
                        let contains = point.x >= frame.origin.x
                            && point.x < frame.origin.x + frame.size.width
                            && point.y >= frame.origin.y
                            && point.y < frame.origin.y + frame.size.height;
                        if contains {
                            found = candidate;
                            break;
                        }
                    }
                }
                found
            }
        };
        if screen.is_null() {
            return None;
        }

        let device_description: *mut AnyObject = msg_send![screen, deviceDescription];
        if device_description.is_null() {
            return None;
        }
        let key = NSString::from_str("NSScreenNumber");
        let number: *mut AnyObject = msg_send![device_description, objectForKey: &*key];
        if number.is_null() {
            return None;
        }
        let display_id: u32 = msg_send![number, unsignedIntValue];
        Some(display_id)
    }
}

#[cfg(not(target_os = "macos"))]
fn quick_terminal_target_display_impl(_mode: noa_config::QuickTerminalScreen) -> Option<u32> {
    None
}

/// The frontmost app's pid at the moment the quick terminal is about to
/// summon itself (Ghostty parity: it restores this app on hide instead of
/// leaving whatever macOS happens to raise next). `None` when the frontmost
/// app is already Noa itself — never store our own pid, or hide would
/// "restore" us to ourselves — or off macOS.
pub(crate) fn frontmost_app_pid() -> Option<i32> {
    frontmost_app_pid_impl()
}

#[cfg(target_os = "macos")]
fn frontmost_app_pid_impl() -> Option<i32> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    // SAFETY: `NSWorkspace` is a live AppKit singleton queried on the main
    // (window-owning) thread; every object pointer is nil-checked before use.
    unsafe {
        let workspace_class = AnyClass::get(c"NSWorkspace")?;
        let workspace: *mut AnyObject = msg_send![workspace_class, sharedWorkspace];
        if workspace.is_null() {
            return None;
        }
        let app: *mut AnyObject = msg_send![workspace, frontmostApplication];
        if app.is_null() {
            return None;
        }
        let pid: i32 = msg_send![app, processIdentifier];
        if pid == std::process::id() as i32 {
            return None;
        }
        Some(pid)
    }
}

#[cfg(not(target_os = "macos"))]
fn frontmost_app_pid_impl() -> Option<i32> {
    None
}

/// Activate the running application identified by `pid` (`NSRunningApplication
/// .activateWithOptions:`), used to restore focus to whatever app was
/// frontmost before the quick terminal was summoned. `false` when the pid no
/// longer resolves to a running application (e.g. it quit while the panel was
/// open) or off macOS.
pub(crate) fn activate_app_with_pid(pid: i32) -> bool {
    activate_app_with_pid_impl(pid)
}

#[cfg(target_os = "macos")]
fn activate_app_with_pid_impl(pid: i32) -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    // NSApplicationActivationOptions: none — just bring the app forward
    // without also unhiding/activating all of its windows.
    const NS_APPLICATION_ACTIVATE_NONE: usize = 0;

    // SAFETY: `NSRunningApplication` is a live AppKit class queried on the
    // main (window-owning) thread; the looked-up object is nil-checked
    // before the selector is sent.
    unsafe {
        let Some(class) = AnyClass::get(c"NSRunningApplication") else {
            return false;
        };
        let app: *mut AnyObject = msg_send![class, runningApplicationWithProcessIdentifier: pid];
        if app.is_null() {
            return false;
        }
        msg_send![app, activateWithOptions: NS_APPLICATION_ACTIVATE_NONE]
    }
}

#[cfg(not(target_os = "macos"))]
fn activate_app_with_pid_impl(_pid: i32) -> bool {
    false
}

/// Whether Noa is currently the active (frontmost) application
/// (`NSApplication.isActive`). Used to guard restoring a stored previous-app
/// pid on quick-terminal hide: if Noa isn't active, the user already switched
/// away on their own and stealing focus back would fight them.
pub(crate) fn app_is_active() -> bool {
    app_is_active_impl()
}

#[cfg(target_os = "macos")]
fn app_is_active_impl() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    // SAFETY: `NSApplication` is a live AppKit singleton queried on the main
    // (window-owning) thread; the shared instance is nil-checked before use.
    unsafe {
        let Some(app_class) = AnyClass::get(c"NSApplication") else {
            return false;
        };
        let app: *mut AnyObject = msg_send![app_class, sharedApplication];
        if app.is_null() {
            return false;
        }
        msg_send![app, isActive]
    }
}

#[cfg(not(target_os = "macos"))]
fn app_is_active_impl() -> bool {
    false
}

/// Bring the whole app to the front (`activateIgnoringOtherApps:`), for the
/// AppleScript application-level `activate` verb (applescript R-5). A no-op off
/// macOS.
#[cfg(target_os = "macos")]
pub(crate) fn activate_app() {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    // SAFETY: runs on the main event-loop thread; `NSApplication` is a live
    // singleton and the pointer is nil-checked before the selector is sent.
    unsafe {
        if let Some(app_class) = AnyClass::get(c"NSApplication") {
            let app: *mut AnyObject = msg_send![app_class, sharedApplication];
            if !app.is_null() {
                let _: () = msg_send![app, activateIgnoringOtherApps: true];
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn toggle_native_fullscreen_impl(window: &Window) -> bool {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return false;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: `ns_view` is winit's live AppKit `NSView` for this window and we
    // are on the main event loop thread. `toggleFullScreen:` is an AppKit
    // window action; a nil sender is the documented programmatic form.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return false;
        }
        let sender: *mut AnyObject = std::ptr::null_mut();
        let _: () = msg_send![ns_window, toggleFullScreen: sender];
    }
    true
}

#[cfg(not(target_os = "macos"))]
fn toggle_native_fullscreen_impl(_window: &Window) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn show_quick_terminal_window_impl(window: &Window) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: command dispatch runs on the main event-loop thread, and the
    // objects are live AppKit objects owned by winit. Each pointer is nil-
    // checked before selectors are sent.
    unsafe {
        if let Some(app_class) = AnyClass::get(c"NSApplication") {
            let app: *mut AnyObject = msg_send![app_class, sharedApplication];
            if !app.is_null() {
                let _: () = msg_send![app, activateIgnoringOtherApps: true];
            }
        }

        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let sender: *mut AnyObject = std::ptr::null_mut();
        let _: () = msg_send![ns_window, makeKeyAndOrderFront: sender];
        let _: () = msg_send![ns_window, orderFrontRegardless];
    }
}

#[cfg(target_os = "macos")]
fn focus_content_view_impl(window: &Window) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: `ns_view` is winit's live AppKit `NSView` for this window and we
    // are on the main event-loop thread. `makeFirstResponder:` is an AppKit
    // window method; both pointers are nil-checked before use.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let _: bool = msg_send![ns_window, makeFirstResponder: ns_view];
    }
}

#[cfg(not(target_os = "macos"))]
fn focus_content_view_impl(_window: &Window) {}

#[cfg(not(target_os = "macos"))]
fn show_quick_terminal_window_impl(window: &Window) {
    window.focus_window();
}

#[cfg(target_os = "macos")]
fn apply(window: &Window) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // NSWindowLevel: float above ordinary windows (NSFloatingWindowLevel = 3).
    const NS_FLOATING_WINDOW_LEVEL: isize = 3;
    // NSWindowCollectionBehavior: canJoinAllSpaces (1<<0) | fullScreenAuxiliary
    // (1<<8) — visible on every Space and allowed over a fullscreen window.
    const NS_COLLECTION_BEHAVIOR: usize = (1 << 0) | (1 << 8);

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: `ns_view` is winit's live AppKit `NSView` for this window and we
    // are on the main (window-owning) thread. `-window` returns the owning
    // `NSWindow` (nil before the view is installed); the setters are plain
    // AppKit property writes.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let _: () = msg_send![ns_window, setLevel: NS_FLOATING_WINDOW_LEVEL];
        let _: () = msg_send![ns_window, setCollectionBehavior: NS_COLLECTION_BEHAVIOR];
        // Don't let the drop-down become the app's "main" window or persist in
        // the window cycle; it is a transient accessory.
        let _: () = msg_send![ns_window, setHidesOnDeactivate: false];
    }
}

#[cfg(not(target_os = "macos"))]
fn apply(_window: &Window) {}

/// The height (physical px) of the window chrome overlapping the top of the
/// content view — titlebar plus native tab bar when the content view is
/// full-size (`transparent` style), 0 when the chrome sits *above* the
/// content (`native`, where `inner_size` already excludes it).
/// Queried live from `NSWindow.contentLayoutRect` so the tab bar
/// appearing/disappearing is picked up on the next relayout. `None` when the
/// AppKit window can't be reached (caller falls back to a constant).
pub(crate) fn top_chrome_inset_px(window: &Window) -> Option<u32> {
    top_chrome_inset_px_impl(window)
}

#[cfg(target_os = "macos")]
fn top_chrome_inset_px_impl(window: &Window) -> Option<u32> {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSRect;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: `ns_view` is winit's live AppKit `NSView` for this window and we
    // are on the main (window-owning) thread. `-window`/`-contentView` return
    // nil-checkable object pointers; `frame`/`contentLayoutRect` are plain
    // struct-returning property reads.
    let inset_pt = unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return None;
        }
        let content_view: *mut AnyObject = msg_send![ns_window, contentView];
        if content_view.is_null() {
            return None;
        }
        // Both rects share the window coordinate space (origin bottom-left):
        // the chrome inset is the gap between the content view's top edge and
        // the layout rect's top edge.
        let view_frame: NSRect = msg_send![content_view, frame];
        let layout: NSRect = msg_send![ns_window, contentLayoutRect];
        (view_frame.size.height - (layout.origin.y + layout.size.height)).max(0.0)
    };
    Some((inset_pt * window.scale_factor()).round() as u32)
}

#[cfg(not(target_os = "macos"))]
fn top_chrome_inset_px_impl(_window: &Window) -> Option<u32> {
    None
}

/// Marker `NSView.identifier` for our opaque titlebar backdrop, so a repeat
/// call finds and refreshes the existing view instead of stacking a second.
#[cfg(target_os = "macos")]
const TITLEBAR_BACKDROP_ID: &str = "noa.titlebar.opaque-backdrop";
/// The frosted variant's identifier. Deliberately distinct from
/// [`TITLEBAR_BACKDROP_ID`] so a `glassmorphism` toggle can tell the two
/// apart and swap them: the views are different AppKit classes, so the
/// color-refresh reuse path can't convert one into the other.
const TITLEBAR_GLASS_BACKDROP_ID: &str = "noa.titlebar.glass-backdrop";

/// Install (or refresh) the view filling the native titlebar + tab-bar strip:
/// an opaque `bg`-colored layer, or — under `glass` — an `NSVisualEffectView`
/// that blurs the desktop behind the window.
///
/// Meaningful for translucent normal windows (`background-opacity < 1.0`) with
/// visible AppKit titlebar/tab chrome: AppKit composites its tab chrome — the
/// lazily-allocated hover highlight `NSVisualEffectView` especially — against
/// undefined semi-transparent underlay pixels, which surfaces as magenta
/// diagonal-stripe garbage on some machines. Both variants exist to give that
/// chrome defined content to composite over; the opaque one (the
/// iTerm2/Ghostty approach) is the default, and the frosted one keeps that
/// guarantee — a vibrancy view's own backing store is AppKit-managed and
/// always defined — while letting the tab strip read as glass instead of a
/// solid bar, which is the whole point of `glassmorphism`. No-op off macOS or
/// when the AppKit hierarchy can't be reached.
///
/// Idempotent per variant; a repeat call (e.g. a theme reload) updates the
/// existing view rather than adding another, and a call in the *other* mode
/// removes the stale variant first.
pub(crate) fn install_titlebar_backdrop(window: &Window, bg: noa_core::Rgb, glass: bool) {
    install_titlebar_backdrop_impl(window, bg, glass);
}

/// Remove Noa's titlebar backdrop view (either variant) when a full-size
/// content view can supply defined pixels itself, such as a visible terminal
/// background image.
pub(crate) fn remove_titlebar_backdrop(window: &Window) {
    remove_titlebar_backdrop_impl(window);
}

#[cfg(target_os = "macos")]
fn install_titlebar_backdrop_impl(window: &Window, bg: noa_core::Rgb, glass: bool) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSRect, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // NSVisualEffectMaterial.headerView — the material AppKit itself uses for
    // titlebar/toolbar strips, so the tab bar keeps its native weighting.
    const NS_VISUAL_EFFECT_MATERIAL_HEADER_VIEW: isize = 10;
    // NSVisualEffectBlendingMode.behindWindow — blur what is *behind the
    // window* (the desktop), not the window's own content below the strip.
    const NS_VISUAL_EFFECT_BLENDING_BEHIND_WINDOW: isize = 0;
    // NSVisualEffectState.active — stay frosted even when the window is not
    // key, matching how the rest of noa's chrome ignores activation state.
    const NS_VISUAL_EFFECT_STATE_ACTIVE: isize = 1;

    // NSWindowOrderingMode::Below — order the backdrop behind its siblings so
    // the tab bar and title controls keep drawing on top of it.
    const NS_WINDOW_BELOW: isize = -1;
    // NSAutoresizingMaskOptions: width- + height-sizable, so the backdrop
    // tracks the strip as the tab bar appears/disappears.
    const NS_VIEW_WIDTH_SIZABLE: usize = 1 << 1;
    const NS_VIEW_HEIGHT_SIZABLE: usize = 1 << 4;
    // The titlebar container's Objective-C class name (private but stable).
    const CONTAINER_CLASS: &[u8] = b"NSTitlebarContainerView";

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
    let identifier = NSString::from_str(if glass {
        TITLEBAR_GLASS_BACKDROP_ID
    } else {
        TITLEBAR_BACKDROP_ID
    });
    // The variant this call replaces, if a previous one installed it.
    let stale_identifier = NSString::from_str(if glass {
        TITLEBAR_BACKDROP_ID
    } else {
        TITLEBAR_GLASS_BACKDROP_ID
    });

    // SAFETY: `ns_view` is winit's live AppKit `NSView` for this window and we
    // are on the main (window-owning) thread. Every selector below is
    // documented AppKit API on the object it is sent to; each object pointer
    // is nil-checked before use. `NSView`/`NSColor` are looked up at runtime
    // (matching `app_actions.rs`) so no extra objc2-app-kit feature is needed.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let content_view: *mut AnyObject = msg_send![ns_window, contentView];
        if content_view.is_null() {
            return;
        }
        // contentView.superview is the NSThemeFrame; the titlebar container is
        // one of its direct subviews.
        let theme_frame: *mut AnyObject = msg_send![content_view, superview];
        if theme_frame.is_null() {
            return;
        }
        let mut queue = vec![theme_frame];
        let mut container: *mut AnyObject = std::ptr::null_mut();
        while let Some(current_view) = queue.pop() {
            if current_view.is_null() {
                continue;
            }
            let class: *const AnyClass = msg_send![current_view, class];
            if let Some(class) = class.as_ref()
                && class
                    .name()
                    .to_bytes()
                    .windows(CONTAINER_CLASS.len())
                    .any(|w| w == CONTAINER_CLASS)
            {
                container = current_view;
                break;
            }
            let subviews: *mut AnyObject = msg_send![current_view, subviews];
            if !subviews.is_null() {
                let count: usize = msg_send![subviews, count];
                for i in 0..count {
                    let subview: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                    if !subview.is_null() {
                        queue.push(subview);
                    }
                }
            }
        }
        if container.is_null() {
            return;
        }

        // The opaque theme background as a CGColor for the layer.
        let Some(color_class) = AnyClass::get(c"NSColor") else {
            return;
        };
        let color: *mut AnyObject = msg_send![
            color_class,
            colorWithSRGBRed: bg.r as f64 / 255.0,
            green: bg.g as f64 / 255.0,
            blue: bg.b as f64 / 255.0,
            alpha: 1.0_f64,
        ];
        if color.is_null() {
            return;
        }
        // `-CGColor` returns `^{CGColor=}`, not an object — the opaque type
        // keeps objc2's debug-mode encoding verification satisfied.
        let cg_color: *mut crate::macos_overlay::cg::CGColor = msg_send![color, CGColor];

        // Idempotency: reuse this variant's existing backdrop (refreshing the
        // opaque one's color — the frosted one has no theme-derived state),
        // and drop the other variant's if a `glassmorphism` toggle left it
        // behind. Both passes walk the same snapshot; the reuse `return` is
        // taken only after the stale removal, so the two never coexist.
        let container_subviews: *mut AnyObject = msg_send![container, subviews];
        if !container_subviews.is_null() {
            let n: usize = msg_send![container_subviews, count];
            let mut reusable: *mut AnyObject = std::ptr::null_mut();
            for i in 0..n {
                let view: *mut AnyObject = msg_send![container_subviews, objectAtIndex: i];
                if view.is_null() {
                    continue;
                }
                let ident: *mut AnyObject = msg_send![view, identifier];
                if ident.is_null() {
                    continue;
                }
                let same: bool = msg_send![ident, isEqualToString: &*identifier];
                if same {
                    reusable = view;
                    continue;
                }
                let stale: bool = msg_send![ident, isEqualToString: &*stale_identifier];
                if stale {
                    let _: () = msg_send![view, removeFromSuperview];
                }
            }
            if !reusable.is_null() {
                if !glass {
                    let layer: *mut AnyObject = msg_send![reusable, layer];
                    if !layer.is_null() {
                        let _: () = msg_send![layer, setBackgroundColor: cg_color];
                    }
                }
                return;
            }
        }

        // Create the backdrop sized to the container: a vibrancy view under
        // `glass`, else the opaque layer-backed one.
        let class_name = if glass {
            c"NSVisualEffectView"
        } else {
            c"NSView"
        };
        let Some(view_class) = AnyClass::get(class_name) else {
            return;
        };
        let bounds: NSRect = msg_send![container, bounds];
        let alloc: *mut AnyObject = msg_send![view_class, alloc];
        let view: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
        if view.is_null() {
            return;
        }
        let _: () = msg_send![view, setIdentifier: &*identifier];
        let _: () =
            msg_send![view, setAutoresizingMask: NS_VIEW_WIDTH_SIZABLE | NS_VIEW_HEIGHT_SIZABLE];
        if glass {
            let _: () = msg_send![view, setMaterial: NS_VISUAL_EFFECT_MATERIAL_HEADER_VIEW];
            let _: () = msg_send![view, setBlendingMode: NS_VISUAL_EFFECT_BLENDING_BEHIND_WINDOW];
            let _: () = msg_send![view, setState: NS_VISUAL_EFFECT_STATE_ACTIVE];
        } else {
            let _: () = msg_send![view, setWantsLayer: true];
            let layer: *mut AnyObject = msg_send![view, layer];
            if !layer.is_null() {
                let _: () = msg_send![layer, setBackgroundColor: cg_color];
                let _: () = msg_send![layer, setOpaque: true];
            }
        }
        // Positioned below all existing subviews so tab-bar chrome stays on top.
        let _: () = msg_send![
            container,
            addSubview: view,
            positioned: NS_WINDOW_BELOW,
            relativeTo: std::ptr::null_mut::<AnyObject>(),
        ];
        // `alloc`/`initWithFrame:` handed us a +1 reference and `addSubview:`
        // took its own; balance ours here, or the view outlives every later
        // `removeFromSuperview` (which only drops the container's) and each
        // `glassmorphism` toggle strands another view — plus, for the
        // vibrancy variant, its backing store — per window.
        let _: () = msg_send![view, release];
    }
}

#[cfg(not(target_os = "macos"))]
fn install_titlebar_backdrop_impl(_window: &Window, _bg: noa_core::Rgb, _glass: bool) {}

#[cfg(target_os = "macos")]
fn remove_titlebar_backdrop_impl(window: &Window) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    const CONTAINER_CLASS: &[u8] = b"NSTitlebarContainerView";

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
    let identifiers = [
        NSString::from_str(TITLEBAR_BACKDROP_ID),
        NSString::from_str(TITLEBAR_GLASS_BACKDROP_ID),
    ];

    unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let content_view: *mut AnyObject = msg_send![ns_window, contentView];
        if content_view.is_null() {
            return;
        }
        let theme_frame: *mut AnyObject = msg_send![content_view, superview];
        if theme_frame.is_null() {
            return;
        }
        let mut queue = vec![theme_frame];
        let mut container: *mut AnyObject = std::ptr::null_mut();
        while let Some(current_view) = queue.pop() {
            if current_view.is_null() {
                continue;
            }
            let class: *const AnyClass = msg_send![current_view, class];
            if let Some(class) = class.as_ref()
                && class
                    .name()
                    .to_bytes()
                    .windows(CONTAINER_CLASS.len())
                    .any(|w| w == CONTAINER_CLASS)
            {
                container = current_view;
                break;
            }
            let subviews: *mut AnyObject = msg_send![current_view, subviews];
            if !subviews.is_null() {
                let count: usize = msg_send![subviews, count];
                for i in 0..count {
                    let subview: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                    if !subview.is_null() {
                        queue.push(subview);
                    }
                }
            }
        }
        if container.is_null() {
            return;
        }

        let container_subviews: *mut AnyObject = msg_send![container, subviews];
        if container_subviews.is_null() {
            return;
        }
        let n: usize = msg_send![container_subviews, count];
        for i in 0..n {
            let view: *mut AnyObject = msg_send![container_subviews, objectAtIndex: i];
            if view.is_null() {
                continue;
            }
            let ident: *mut AnyObject = msg_send![view, identifier];
            if ident.is_null() {
                continue;
            }
            for identifier in &identifiers {
                let same: bool = msg_send![ident, isEqualToString: &**identifier];
                if same {
                    let _: () = msg_send![view, removeFromSuperview];
                    break;
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn remove_titlebar_backdrop_impl(_window: &Window) {}

pub(crate) fn set_window_background_color(window: &Window, bg: noa_core::Rgb, alpha: f32) {
    set_window_background_color_impl(window, bg, alpha);
}

#[cfg(target_os = "macos")]
fn set_window_background_color_impl(window: &Window, bg: noa_core::Rgb, alpha: f32) {
    use objc2::msg_send;
    use objc2::runtime::AnyClass;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<objc2::runtime::AnyObject>();

    unsafe {
        let ns_window: *mut objc2::runtime::AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }

        let Some(color_class) = AnyClass::get(c"NSColor") else {
            return;
        };
        let color: *mut objc2::runtime::AnyObject = msg_send![
            color_class,
            colorWithSRGBRed: bg.r as f64 / 255.0,
            green: bg.g as f64 / 255.0,
            blue: bg.b as f64 / 255.0,
            alpha: alpha as f64,
        ];
        if color.is_null() {
            return;
        }

        let _: () = msg_send![ns_window, setBackgroundColor: color];
    }
}

#[cfg(not(target_os = "macos"))]
fn set_window_background_color_impl(_window: &Window, _bg: noa_core::Rgb, _alpha: f32) {}

/// Set (or clear) the titlebar proxy icon: `NSWindow.representedURL`, the
/// folder/file glyph Finder can Cmd-click or drag from (REQ-PXI-2).
/// `path: None` clears it to `nil`. No file-existence check is made
/// (REQ-PXI-5, Ghostty parity) — a stale/deleted directory still sets it.
pub(crate) fn set_represented_url(window: &Window, path: Option<&str>) {
    set_represented_url_impl(window, path);
}

#[cfg(target_os = "macos")]
fn set_represented_url_impl(window: &Window, path: Option<&str>) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: `ns_view` is winit's live AppKit `NSView` for this window and
    // we are on the main (window-owning) thread. `setRepresentedURL:` is a
    // plain AppKit property write that accepts nil to clear the icon.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let Some(path) = path else {
            let nil: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![ns_window, setRepresentedURL: nil];
            return;
        };
        let Some(url_class) = AnyClass::get(c"NSURL") else {
            return;
        };
        let ns_path = NSString::from_str(path);
        let url: *mut AnyObject = msg_send![url_class, fileURLWithPath: &*ns_path];
        if url.is_null() {
            return;
        }
        let _: () = msg_send![ns_window, setRepresentedURL: url];
    }
}

#[cfg(not(target_os = "macos"))]
fn set_represented_url_impl(_window: &Window, _path: Option<&str>) {}

/// Show the system dictionary/definition popup for `text`, anchored at
/// `(point_x, point_y)` — AppKit view coordinates: points, bottom-left
/// origin (Quick Look force-click, REQ-QLK-4). `font_name`/`font_size` are a
/// best-effort `NSFont` attribute (REQ-QLK-6): a lookup failure still shows
/// the popup, just without a font attribute.
pub(crate) fn show_definition(
    window: &Window,
    text: &str,
    font_name: Option<&str>,
    font_size: f32,
    point_x: f64,
    point_y: f64,
) {
    show_definition_impl(window, text, font_name, font_size, point_x, point_y);
}

#[cfg(target_os = "macos")]
fn show_definition_impl(
    window: &Window,
    text: &str,
    font_name: Option<&str>,
    font_size: f32,
    point_x: f64,
    point_y: f64,
) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSPoint, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();
    let ns_text = NSString::from_str(text);
    let point = NSPoint {
        x: point_x,
        y: point_y,
    };

    let font = font_name.and_then(|name| resolve_font(name, font_size));

    // SAFETY: main (window-owning) thread; every object pointer is
    // nil-checked before use. `NSAttributedString`/`NSDictionary` are built
    // via the codebase's raw `AnyClass::get` + `msg_send!` pattern (as
    // `NSColor`/`NSView` already are above) rather than objc2-foundation's
    // typed, feature-gated wrappers — that feature isn't declared in this
    // crate (only `muda` pulls in `NSAttributedString` transitively today),
    // so relying on it would be fragile and declaring it is an unneeded
    // Cargo.toml change for this one call.
    unsafe {
        let Some(string_class) = AnyClass::get(c"NSAttributedString") else {
            return;
        };
        let alloc: *mut AnyObject = msg_send![string_class, alloc];
        if alloc.is_null() {
            return;
        }

        // `NSFontAttributeName`'s value is the stable, documented string
        // `"NSFont"` — used directly rather than linking the constant symbol.
        let dict: *mut AnyObject = match font.zip(AnyClass::get(c"NSDictionary")) {
            Some((font, dict_class)) => {
                let key = NSString::from_str("NSFont");
                msg_send![dict_class, dictionaryWithObject: font, forKey: &*key]
            }
            None => std::ptr::null_mut(),
        };

        let attributed: *mut AnyObject = if dict.is_null() {
            msg_send![alloc, initWithString: &*ns_text]
        } else {
            msg_send![alloc, initWithString: &*ns_text, attributes: dict]
        };
        if attributed.is_null() {
            return;
        }

        let _: () =
            msg_send![ns_view, showDefinitionForAttributedString: attributed, atPoint: point];

        // `alloc`+`initWithString:`/`initWithString:attributes:` above
        // yielded a +1-retained object; release our reference now that
        // `showDefinitionForAttributedString:atPoint:` (which retains its
        // own copy internally) has returned.
        let _: () = msg_send![attributed, release];
    }
}

#[cfg(not(target_os = "macos"))]
fn show_definition_impl(
    _window: &Window,
    _text: &str,
    _font_name: Option<&str>,
    _font_size: f32,
    _point_x: f64,
    _point_y: f64,
) {
}

/// Resolves `name`/`size` to a live `NSFont` via `fontWithName:size:`,
/// returning `None` on lookup failure (unknown family) rather than
/// panicking (REQ-QLK-6) — the caller still shows the definition popup,
/// just without a font attribute.
#[cfg(target_os = "macos")]
fn resolve_font(name: &str, size: f32) -> Option<*mut objc2::runtime::AnyObject> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    let font_class = AnyClass::get(c"NSFont")?;
    let ns_name = NSString::from_str(name);
    // SAFETY: `fontWithName:size:` is a plain AppKit class method; an
    // unknown family name returns nil rather than throwing.
    let font: *mut AnyObject =
        unsafe { msg_send![font_class, fontWithName: &*ns_name, size: f64::from(size)] };
    if font.is_null() { None } else { Some(font) }
}

/// The `com.apple.trackpad.forceClick` user default (REQ-QLK-1): fires when
/// the key is absent or `true` (Apple's factory default is force-click
/// enabled), and is suppressed only when it's explicitly `false` — a bare
/// `boolForKey:` would return `false` for an absent key and silently disable
/// Quick Look on never-customized systems, so the key's presence is checked
/// first via `objectForKey:`.
pub(crate) fn force_click_preference_enabled() -> bool {
    force_click_preference_enabled_impl()
}

#[cfg(target_os = "macos")]
fn force_click_preference_enabled_impl() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    let Some(defaults_class) = AnyClass::get(c"NSUserDefaults") else {
        return true;
    };
    let key = NSString::from_str("com.apple.trackpad.forceClick");

    // SAFETY: `NSUserDefaults`/`objectForKey:`/`boolForKey:` are plain,
    // main-thread-safe Foundation reads.
    unsafe {
        let defaults: *mut AnyObject = msg_send![defaults_class, standardUserDefaults];
        if defaults.is_null() {
            return true;
        }
        let value: *mut AnyObject = msg_send![defaults, objectForKey: &*key];
        if value.is_null() {
            return true;
        }
        msg_send![defaults, boolForKey: &*key]
    }
}

#[cfg(not(target_os = "macos"))]
fn force_click_preference_enabled_impl() -> bool {
    true
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    // AC-QLK-8: an unknown font family must not panic, and resolves to
    // `None` so the caller falls back to no font attribute.
    #[test]
    fn resolve_font_returns_none_for_an_unknown_family() {
        assert!(resolve_font("Definitely-Not-A-Real-Font-XYZ-12345", 12.0).is_none());
    }
}

/// Grow or shrink `window` by `dw`×`dh` points (a terminal-area delta, so
/// titlebar and sidebar chrome stay as they are), clamped to the screen's
/// visible frame with the top-left corner kept in place — Ghostty's
/// `TerminalController.resizeWindow`. A no-op when the NSWindow can't be
/// reached.
pub(crate) fn resize_window_by(window: &Window, dw: f64, dh: f64) {
    resize_window_by_impl(window, dw, dh);
}

#[cfg(target_os = "macos")]
fn resize_window_by_impl(window: &Window, dw: f64, dh: f64) {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::NSRect;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let ns_view = appkit.ns_view.as_ptr().cast::<AnyObject>();

    // SAFETY: `ns_view` is winit's live AppKit `NSView` and we are on the main
    // (window-owning) thread. Object returns are nil-checked; `frame` and
    // `visibleFrame` are struct-returning property reads.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let mut screen: *mut AnyObject = msg_send![ns_window, screen];
        if screen.is_null() {
            screen = msg_send![objc2::class!(NSScreen), mainScreen];
        }
        if screen.is_null() {
            return;
        }
        let visible: NSRect = msg_send![screen, visibleFrame];
        let current: NSRect = msg_send![ns_window, frame];

        // Clamp to the screen first so the terminal is resized only once, and
        // keep the top edge (AppKit's origin is bottom-left).
        let mut frame = current;
        frame.size.width = (current.size.width + dw).min(visible.size.width);
        frame.size.height = (current.size.height + dh).min(visible.size.height);
        frame.origin.y = current.origin.y + current.size.height - frame.size.height;
        // Then keep the whole window on screen (Ghostty's `constrainToScreen`).
        let max_x = visible.origin.x + visible.size.width - frame.size.width;
        let max_y = visible.origin.y + visible.size.height - frame.size.height;
        frame.origin.x = frame.origin.x.min(max_x).max(visible.origin.x);
        frame.origin.y = frame.origin.y.min(max_y).max(visible.origin.y);
        let _: () = msg_send![ns_window, setFrame: frame, display: Bool::YES];
    }
}

#[cfg(not(target_os = "macos"))]
fn resize_window_by_impl(_window: &Window, _dw: f64, _dh: f64) {}
