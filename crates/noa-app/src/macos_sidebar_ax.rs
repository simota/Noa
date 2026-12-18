//! The session sidebar in the macOS accessibility tree (SB-8). The sidebar is
//! drawn only into a GPU texture, so without this VoiceOver finds the
//! terminals but not who waits on the person. Each window gets an `AXList`
//! named "Sessions" over the sidebar band, one `AXRow` per visible card (its
//! label carries the name, the state word, the program, the branch, the cwd
//! and the age; the current card is selected; pressing it goes to that
//! session) and an `AXButton` for the `+` new-session button. Like the
//! terminal elements (`macos_accessibility`), the container never takes
//! mouse events.
//!
//! The main thread hands [`SidebarAx::sync`] the cards it lays out; the sync
//! is a no-op unless they changed.

use crate::session_store::SessionCardId;
use crate::split_tree::Rect;

/// One card as the accessibility tree shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AxCard {
    pub(crate) id: SessionCardId,
    /// A tab's own row in the sidebar's tab list. Its `id` is its focused
    /// pane's card, which that pane's row under the expanded tab also has.
    pub(crate) tab_row: bool,
    pub(crate) label: String,
    /// The window's current session.
    pub(crate) selected: bool,
    /// Physical-pixel rect relative to the content view's top-left.
    pub(crate) rect: Rect,
}

/// What a window's sidebar exposes: nothing while the sidebar is hidden.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AxSidebar {
    pub(crate) band: Option<Rect>,
    pub(crate) new_button: Option<Rect>,
    pub(crate) cards: Vec<AxCard>,
}

/// The accessibility elements of one window's sidebar.
#[derive(Default)]
pub(crate) struct SidebarAx {
    /// A hash of what [`Self::shown`] was built from, so an unchanged
    /// sidebar is skipped before any label is formatted.
    signature: Option<u64>,
    shown: AxSidebar,
    scale_factor: f64,
    #[cfg(target_os = "macos")]
    imp: Option<imp::Elements>,
}

impl SidebarAx {
    /// Whether the sidebar built from `signature` is already shown;
    /// remembers `signature` otherwise.
    pub(crate) fn is_current(&mut self, signature: u64) -> bool {
        let current = self.signature == Some(signature);
        self.signature = Some(signature);
        current
    }

    /// Bring the window's sidebar elements in line with `sidebar`. Cheap
    /// when nothing changed. `press` is how a pressed row or button reaches
    /// the app.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub(crate) fn sync(
        &mut self,
        window: &winit::window::Window,
        scale_factor: f64,
        sidebar: AxSidebar,
        press: &winit::event_loop::EventLoopProxy<crate::events::UserEvent>,
    ) {
        if sidebar == self.shown && scale_factor == self.scale_factor {
            return;
        }
        if sidebar.band.is_none() {
            self.detach();
            self.scale_factor = scale_factor;
            return;
        }
        #[cfg(target_os = "macos")]
        let synced = imp::sync(&mut self.imp, window, scale_factor, &sidebar, press);
        #[cfg(not(target_os = "macos"))]
        let synced = true;
        if synced {
            self.shown = sidebar;
            self.scale_factor = scale_factor;
        }
    }

    /// Take the list off the window it hangs from: while the sidebar is
    /// hidden, and for a tab that leaves the front of an OS window it
    /// shares, closes, or moves to another window. The next sync with a
    /// shown sidebar puts it on the tab's window again.
    pub(crate) fn detach(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(elements) = self.imp.take() {
            imp::detach(elements);
        }
        self.shown = AxSidebar::default();
        self.scale_factor = 0.0;
    }
}

impl Drop for SidebarAx {
    fn drop(&mut self) {
        self.detach();
    }
}

/// The spoken label of a card: name, then the state word, program,
/// detail, branch and cwd, comma-separated and never truncated — the full
/// text the card has to cut. The age is left out: it would go stale between
/// rebuilds.
pub(crate) fn card_label(
    name: &str,
    state: Option<&str>,
    program: &str,
    detail: &str,
    branch: &str,
    cwd: &str,
) -> String {
    let mut parts: Vec<String> = vec![name.to_string()];
    parts.extend(state.map(str::to_string));
    parts.push(program.to_string());
    if !detail.is_empty() {
        parts.push(detail.to_string());
    }
    if !branch.is_empty() {
        parts.push(format!("branch {branch}"));
    }
    if !cwd.is_empty() {
        parts.push(cwd.to_string());
    }
    parts.retain(|part| !part.is_empty());
    parts.join(", ")
}

/// Ask VoiceOver (or any active AX client) to speak `text` now, e.g. when a
/// session starts waiting on the person in a window the person is not
/// looking at. A no-op off macOS.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub(crate) fn announce(text: &str) {
    #[cfg(target_os = "macos")]
    imp::announce(text);
}

/// Physical-pixel rect → point rect, the container being the content view.
pub(crate) fn rect_points(rect: Rect, scale_factor: f64) -> (f64, f64, f64, f64) {
    crate::macos_accessibility::pane_frame_points(rect, scale_factor)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;

    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSAccessibilityElement, NSResponder, NSView};
    use objc2_foundation::{
        MainThreadMarker, NSArray, NSObject, NSPoint, NSRect, NSSize, NSString,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::event_loop::EventLoopProxy;

    use super::{AxSidebar, rect_points};
    use crate::commands::AppCommand;
    use crate::events::UserEvent;
    use crate::session_store::SessionCardId;

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        static NSAccessibilityAnnouncementRequestedNotification: *const AnyObject;
        static NSAccessibilityAnnouncementKey: *const AnyObject;
        static NSAccessibilityPriorityKey: *const AnyObject;
        static NSAccessibilityTitleChangedNotification: *const AnyObject;
        static NSAccessibilitySelectedChildrenChangedNotification: *const AnyObject;
        static NSAccessibilityLayoutChangedNotification: *const AnyObject;
        fn NSAccessibilityPostNotification(element: *mut AnyObject, notification: *const AnyObject);
        fn NSAccessibilityPostNotificationWithUserInfo(
            element: *mut AnyObject,
            notification: *const AnyObject,
            user_info: *mut AnyObject,
        );
    }

    // `NSAccessibilityPriorityHigh` (NSAccessibilityConstants.h).
    const AX_PRIORITY_HIGH: isize = 90;

    /// What a row or button does when pressed; also the row's identity,
    /// so a row that stays in the sidebar stays the same object.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Press {
        Card { id: SessionCardId, tab_row: bool },
        NewSession,
    }

    pub(crate) struct RowState {
        role: &'static str,
        label: String,
        selected: bool,
        /// Frame in the container's (flipped, point) coordinates.
        frame: NSRect,
        press: Press,
        container: Weak<AnyObject>,
        proxy: EventLoopProxy<UserEvent>,
    }

    define_class!(
        // SAFETY:
        // - NSView has no subclassing requirements.
        // - `NoaSidebarAxContainer` does not implement `Drop`.
        #[unsafe(super(NSView, NSResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NoaSidebarAxContainer"]
        #[ivars = std::cell::Cell<NSRect>]
        pub(crate) struct SidebarAxContainer;

        impl SidebarAxContainer {
            /// Never a mouse target: every event falls through to winit's
            /// content view underneath.
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> *mut AnyObject {
                std::ptr::null_mut()
            }

            #[unsafe(method(isFlipped))]
            fn is_flipped(&self) -> bool {
                true
            }

            #[unsafe(method(isAccessibilityElement))]
            fn is_accessibility_element(&self) -> bool {
                true
            }

            #[unsafe(method_id(accessibilityRole))]
            fn role(&self) -> Retained<NSString> {
                NSString::from_str("AXList")
            }

            #[unsafe(method_id(accessibilityLabel))]
            fn label(&self) -> Retained<NSString> {
                NSString::from_str("Sessions")
            }

            #[unsafe(method_id(accessibilityIdentifier))]
            fn identifier(&self) -> Retained<NSString> {
                NSString::from_str("noa-sessions")
            }

            /// The sidebar band, not the whole content view the container
            /// spans: VoiceOver outlines the list where the cards are.
            #[unsafe(method(accessibilityFrame))]
            fn frame(&self) -> NSRect {
                screen_frame(self, self.ivars().get())
            }
        }
    );

    impl SidebarAxContainer {
        /// A container covering `view`, beneath its other subviews.
        fn install(mtm: MainThreadMarker, view: &AnyObject) -> Retained<Self> {
            // SAFETY: main thread; `view` is winit's live content view.
            unsafe {
                let bounds: NSRect = msg_send![view, bounds];
                let this = Self::alloc(mtm).set_ivars(std::cell::Cell::new(NSRect::ZERO));
                let this: Retained<Self> = msg_send![super(this), initWithFrame: bounds];
                // NSViewWidthSizable | NSViewHeightSizable.
                let _: () = msg_send![&*this, setAutoresizingMask: 2usize | 16usize];
                let _: () = msg_send![
                    view,
                    addSubview: &*this,
                    positioned: -1isize,
                    relativeTo: std::ptr::null::<AnyObject>(),
                ];
                this
            }
        }
    }

    define_class!(
        // SAFETY:
        // - NSAccessibilityElement has no subclassing requirements.
        // - `NoaSidebarAxRow` does not implement `Drop`.
        #[unsafe(super(NSAccessibilityElement, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NoaSidebarAxRow"]
        #[ivars = RefCell<RowState>]
        pub(crate) struct SidebarAxRow;

        impl SidebarAxRow {
            #[unsafe(method(isAccessibilityElement))]
            fn is_accessibility_element(&self) -> bool {
                true
            }

            #[unsafe(method_id(accessibilityRole))]
            fn role(&self) -> Retained<NSString> {
                NSString::from_str(self.ivars().borrow().role)
            }

            #[unsafe(method_id(accessibilityLabel))]
            fn label(&self) -> Retained<NSString> {
                NSString::from_str(&self.ivars().borrow().label)
            }

            #[unsafe(method(isAccessibilitySelected))]
            fn is_selected(&self) -> bool {
                self.ivars().borrow().selected
            }

            #[unsafe(method(accessibilityPerformPress))]
            fn perform_press(&self) -> bool {
                let state = self.ivars().borrow();
                let event = match state.press {
                    Press::Card { id, .. } => UserEvent::SidebarFocusCard(id),
                    Press::NewSession => UserEvent::AppCommand(AppCommand::NewTab),
                };
                state.proxy.send_event(event).is_ok()
            }

            #[unsafe(method(accessibilityFrame))]
            fn frame(&self) -> NSRect {
                let state = self.ivars().borrow();
                state
                    .container
                    .load()
                    .map_or(NSRect::ZERO, |view| screen_frame(&view, state.frame))
            }

            #[unsafe(method_id(accessibilityParent))]
            fn parent(&self) -> Option<Retained<AnyObject>> {
                self.ivars().borrow().container.load()
            }
        }
    );

    /// `rect` (the container view's flipped point coordinates) on screen.
    fn screen_frame(view: &AnyObject, rect: NSRect) -> NSRect {
        // SAFETY: a live view on the main thread; `window` may be nil,
        // checked before use.
        unsafe {
            let in_window: NSRect =
                msg_send![view, convertRect: rect, toView: std::ptr::null::<AnyObject>()];
            let window: *mut AnyObject = msg_send![view, window];
            if window.is_null() {
                return NSRect::ZERO;
            }
            msg_send![window, convertRectToScreen: in_window]
        }
    }

    impl SidebarAxRow {
        fn new(mtm: MainThreadMarker, state: RowState) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(RefCell::new(state));
            unsafe { msg_send![super(this), init] }
        }
    }

    pub(crate) struct Elements {
        container: Retained<SidebarAxContainer>,
        rows: Vec<Retained<SidebarAxRow>>,
    }

    pub(super) fn detach(elements: Elements) {
        // SAFETY: main thread (the sidebar is synced or a tab torn down
        // there); the container is a live NSView, in a superview or not.
        unsafe {
            let _: () = msg_send![&*elements.container, removeFromSuperview];
        }
    }

    /// Post `notification` for `element` (a no-op when AppKit lacks the
    /// constant).
    fn post(element: &AnyObject, notification: *const AnyObject) {
        let ptr = (element as *const AnyObject).cast_mut();
        // SAFETY: main thread; `element` is a live AX element and
        // `notification` one of AppKit's static notification names.
        unsafe {
            if !notification.is_null() {
                NSAccessibilityPostNotification(ptr, notification);
            }
        }
    }

    fn content_view(window: &winit::window::Window) -> Option<Retained<AnyObject>> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        let view = appkit.ns_view.as_ptr().cast::<AnyObject>();
        // SAFETY: winit owns this live view for the window's lifetime; we
        // only retain it for the duration of the sync.
        unsafe { Retained::retain(view) }
    }

    fn frame(rect: crate::split_tree::Rect, scale_factor: f64) -> NSRect {
        let (x, y, w, h) = rect_points(rect, scale_factor);
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    /// Bring the window's rows in line with `sidebar`. A row whose card
    /// (or the `+` button) is still listed stays the same object and is
    /// updated in place, so the VoiceOver cursor resting on it stays put;
    /// the list's children are replaced only when the set or order of rows
    /// changed. `false` when the window's view could not be reached (the
    /// caller retries on its next pass).
    pub(super) fn sync(
        elements: &mut Option<Elements>,
        window: &winit::window::Window,
        scale_factor: f64,
        sidebar: &AxSidebar,
        proxy: &EventLoopProxy<UserEvent>,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(view) = content_view(window) else {
            return false;
        };
        let elements = elements.get_or_insert_with(|| Elements {
            container: SidebarAxContainer::install(mtm, &view),
            rows: Vec::new(),
        });
        let container_object: &AnyObject = &elements.container;
        let mut wanted = Vec::new();
        if sidebar.band.is_some() {
            if let Some(rect) = sidebar.new_button {
                wanted.push((
                    "AXButton",
                    "New Session".to_string(),
                    false,
                    rect,
                    Press::NewSession,
                ));
            }
            for card in &sidebar.cards {
                wanted.push((
                    "AXRow",
                    card.label.clone(),
                    card.selected,
                    card.rect,
                    Press::Card {
                        id: card.id,
                        tab_row: card.tab_row,
                    },
                ));
            }
        }
        let mut retitled = Vec::new();
        let mut reselected = false;
        let mut moved = false;
        let rows: Vec<Retained<SidebarAxRow>> = wanted
            .into_iter()
            .map(|(role, label, selected, rect, press)| {
                let frame = frame(rect, scale_factor);
                let existing = elements
                    .rows
                    .iter()
                    .find(|row| row.ivars().borrow().press == press)
                    .cloned();
                match existing {
                    Some(row) => {
                        {
                            let mut state = row.ivars().borrow_mut();
                            if state.label != label {
                                state.label = label;
                                retitled.push(row.clone());
                            }
                            reselected |= state.selected != selected;
                            state.selected = selected;
                            moved |= state.frame != frame;
                            state.frame = frame;
                        }
                        row
                    }
                    None => SidebarAxRow::new(
                        mtm,
                        RowState {
                            role,
                            label,
                            selected,
                            frame,
                            press,
                            container: Weak::new(container_object),
                            proxy: proxy.clone(),
                        },
                    ),
                }
            })
            .collect();
        let same_rows = rows.len() == elements.rows.len()
            && rows
                .iter()
                .zip(&elements.rows)
                .all(|(new, old)| Retained::as_ptr(new) == Retained::as_ptr(old));
        let band = sidebar
            .band
            .map_or(NSRect::ZERO, |band| frame(band, scale_factor));
        moved |= elements.container.ivars().get() != band;
        elements.container.ivars().set(band);
        if !same_rows {
            let children: Vec<&AnyObject> = rows.iter().map(|row| -> &AnyObject { row }).collect();
            let array = NSArray::from_slice(&children);
            // SAFETY: NSView's NSAccessibility setter, on the main thread;
            // the array retains every element.
            unsafe {
                let _: () = msg_send![&*elements.container, setAccessibilityChildren: &*array];
            }
        }
        // SAFETY (each `post`): reading AppKit's static notification names.
        for row in &retitled {
            post(row, unsafe { NSAccessibilityTitleChangedNotification });
        }
        if reselected {
            post(container_object, unsafe {
                NSAccessibilitySelectedChildrenChangedNotification
            });
        }
        if moved || !same_rows {
            post(container_object, unsafe {
                NSAccessibilityLayoutChangedNotification
            });
        }
        elements.rows = rows;
        true
    }

    pub(super) fn announce(text: &str) {
        if text.is_empty() || MainThreadMarker::new().is_none() {
            return;
        }
        // SAFETY: main thread; AppKit's static constants are nil-checked and
        // the dictionary and number are nil-checked before use.
        unsafe {
            if NSAccessibilityAnnouncementRequestedNotification.is_null()
                || NSAccessibilityAnnouncementKey.is_null()
                || NSAccessibilityPriorityKey.is_null()
            {
                return;
            }
            let (Some(dict_class), Some(num_class), Some(app_class)) = (
                AnyClass::get(c"NSMutableDictionary"),
                AnyClass::get(c"NSNumber"),
                AnyClass::get(c"NSApplication"),
            ) else {
                return;
            };
            let dict: *mut AnyObject = msg_send![dict_class, dictionary];
            let priority: *mut AnyObject =
                msg_send![num_class, numberWithInteger: AX_PRIORITY_HIGH];
            let app: *mut AnyObject = msg_send![app_class, sharedApplication];
            if dict.is_null() || priority.is_null() || app.is_null() {
                return;
            }
            let text = NSString::from_str(text);
            let _: () = msg_send![dict, setObject: &*text, forKey: NSAccessibilityAnnouncementKey];
            let _: () = msg_send![dict, setObject: priority, forKey: NSAccessibilityPriorityKey];
            NSAccessibilityPostNotificationWithUserInfo(
                app,
                NSAccessibilityAnnouncementRequestedNotification,
                dict,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_label_says_everything_the_card_cuts_with_a_wait_first() {
        assert_eq!(
            card_label(
                "noa",
                Some("approval needed"),
                "Claude Code",
                "Bash: cargo test",
                "feature/x",
                "~/repos/noa",
            ),
            "noa, approval needed, Claude Code, Bash: cargo test, branch feature/x, ~/repos/noa"
        );
        assert_eq!(
            card_label("shell", None, "zsh", "", "", "~"),
            "shell, zsh, ~"
        );
    }
}
