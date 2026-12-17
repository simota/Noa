//! Terminal panes in the macOS accessibility tree (agent-automation
//! REQ-014/015). Each split pane is an `AXTextArea` element inside an
//! `AXGroup` container view laid over the tab's content (spec L2.2's
//! dedicated-view placement): assistants that read the AX tree find every
//! terminal, its on-screen frame and its text, while the content view's own
//! subviews (native overlay cards, text panels) keep their AX presence. The
//! container never takes mouse events.
//!
//! Values are computed on demand inside the AX getters (which AppKit calls on
//! the main thread); nothing is pushed or polled while no client asks
//! (agent-automation CFR-002). The main thread only keeps each element's
//! geometry/focus current via [`WindowAx::sync`], which is a no-op unless the
//! window's pane layout changed.
//!
//! Ghostty analog: `SurfaceView_AppKit`'s accessibility conformance.

use crate::macos_applescript::TerminalHandle;
use crate::split_tree::Rect;

/// One pane as the accessibility tree should show it.
#[derive(Clone)]
pub(crate) struct AxPane {
    /// The pane's `PaneId` (also its AppleScript terminal id).
    pub(crate) id: u64,
    /// Physical-pixel rect relative to the content view's top-left.
    pub(crate) rect: Rect,
    /// Whether this is the tab's focused pane.
    pub(crate) focused: bool,
    pub(crate) terminal: Option<TerminalHandle>,
    /// The pane's state words for its accessibility title: the agent's state
    /// and copy mode ([`ax_status`]).
    pub(crate) status: Option<std::borrow::Cow<'static, str>>,
    /// While the search prompt is open on this pane, what it shows: the
    /// typed query and its result ([`search_ax_summary`]), for the title.
    pub(crate) search: Option<String>,
}

/// What copy mode adds to a pane's accessibility title: the mode and that
/// the view no longer follows output.
pub(crate) const COPY_MODE_AX_STATE: &str = "copy mode, output held";

/// A pane's state words for its accessibility title: the agent's state word
/// and copy mode, comma-separated; `None` when neither applies.
/// Borrowed unless both apply, since this runs on every event-loop pass.
pub(crate) fn ax_status(
    agent: Option<&'static str>,
    copy_mode: Option<&'static str>,
) -> Option<std::borrow::Cow<'static, str>> {
    match (agent, copy_mode) {
        (Some(agent), Some(copy_mode)) => Some(format!("{agent}, {copy_mode}").into()),
        (one, other) => one.or(other).map(std::borrow::Cow::Borrowed),
    }
}

/// The search prompt as the pane's title says it: the query and where the
/// active match stands, or that nothing matches.
/// The search prompt as its pane's accessibility title reads it: the query
/// typed (`typed`) and, once it has been searched (`searched` is the query
/// the results are for), where the result stands.
pub(crate) fn search_ax_summary(
    typed: &str,
    searched: &str,
    total: usize,
    active: Option<usize>,
) -> String {
    if typed.is_empty() {
        return "find".to_string();
    }
    if typed != searched {
        return format!("find \u{201C}{typed}\u{201D}: searching");
    }
    match (total, active) {
        (0, _) => format!("find \u{201C}{typed}\u{201D}: no matches"),
        (total, Some(index)) => format!("find \u{201C}{typed}\u{201D}: {} of {total}", index + 1),
        (total, None) => format!("find \u{201C}{typed}\u{201D}: {total} matches"),
    }
}

/// Whether `summary` ([`search_ax_summary`]) reports a result rather than a
/// search still running or an empty prompt.
pub(crate) fn search_settled(summary: &str) -> bool {
    summary.contains(": ") && !summary.ends_with(": searching")
}

/// A pane's accessibility title: its name, then its state, then the search,
/// each after an em dash, so VoiceOver reads who waits before the search.
pub(crate) fn pane_ax_title(name: &str, status: Option<&str>, search: Option<&str>) -> String {
    [Some(name).filter(|name| !name.is_empty()), status, search]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" \u{2014} ")
}

/// What a pane's accessibility element was last synced to.
type AxLayout = (
    u64,
    Rect,
    bool,
    Option<std::borrow::Cow<'static, str>>,
    Option<String>,
);

/// `panes` as the layout [`WindowAx::sync`] compares: a change in any of it
/// (the search the title reads included) re-syncs the elements.
fn ax_layout(panes: &[AxPane]) -> Vec<AxLayout> {
    panes
        .iter()
        .map(|pane| {
            (
                pane.id,
                pane.rect,
                pane.focused,
                pane.status.clone(),
                pane.search.clone(),
            )
        })
        .collect()
}

/// The accessibility elements of one tab (native window).
#[derive(Default)]
pub(crate) struct WindowAx {
    /// The `(id, rect, focused, status, search)` layout the elements
    /// were last synced to.
    layout: Vec<AxLayout>,
    scale_factor: f64,
    /// Whether a modal overlay card currently covers this window, suppressing
    /// `TerminalAxElement::is_focused` while winit keeps first responder.
    modal_open: bool,
    #[cfg(target_os = "macos")]
    elements: Vec<(u64, objc2::rc::Retained<imp::TerminalAxElement>)>,
    #[cfg(target_os = "macos")]
    container: Option<objc2::rc::Retained<imp::TerminalAxContainer>>,
    /// The tab overview's tiles while it is up over this window (PANE-1).
    #[cfg(target_os = "macos")]
    pub(crate) overview: crate::macos_overview_ax::OverviewAx,
}

impl WindowAx {
    /// Bring the window's elements in line with `panes` (REQ-015). Cheap when
    /// nothing changed: compares the lock-free layout first.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub(crate) fn sync(
        &mut self,
        window: &winit::window::Window,
        scale_factor: f64,
        panes: &[AxPane],
        modal_open: bool,
    ) {
        let layout = ax_layout(panes);
        if layout == self.layout
            && scale_factor == self.scale_factor
            && modal_open == self.modal_open
        {
            return;
        }
        #[cfg(target_os = "macos")]
        let synced = imp::sync(self, window, scale_factor, panes, modal_open);
        #[cfg(not(target_os = "macos"))]
        let synced = true;
        // Remember the layout only once it is applied, so a sync that could
        // not reach the view is retried on the next pass.
        if synced {
            self.layout = layout;
            self.scale_factor = scale_factor;
            self.modal_open = modal_open;
        }
    }

    /// Update whether a modal overlay suppresses terminal AX focus. Returns
    /// `true` when the state actually changed.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn set_modal_open(&mut self, modal_open: bool) -> bool {
        if self.modal_open == modal_open {
            return false;
        }
        self.modal_open = modal_open;
        #[cfg(target_os = "macos")]
        imp::set_modal_open(self, modal_open);
        true
    }

    /// Clear modal focus suppression after the last modal overlay view has
    /// been removed and notify VoiceOver that AX focus returned to the
    /// focused terminal pane. Returns `true` when focus was restored.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn restore_focus_after_modal(&mut self) -> bool {
        if !self.set_modal_open(false) {
            return false;
        }
        #[cfg(target_os = "macos")]
        imp::post_focus_changed_to_focused_pane(self);
        true
    }

    #[cfg(test)]
    pub(crate) fn modal_open(&self) -> bool {
        self.modal_open
    }

    /// Take the elements off the window they hang from, for a tab that
    /// leaves the front of an OS window it shares, closes, or moves to
    /// another window. The next sync puts them on the tab's window again.
    pub(crate) fn detach(&mut self) {
        #[cfg(target_os = "macos")]
        imp::detach(self);
        self.layout.clear();
        self.scale_factor = 0.0;
    }
}

impl Drop for WindowAx {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Whether a terminal pane should report `AXFocused = true`. Any open modal
/// overlay card steals keyboard and AX focus from the underlying pane even
/// though winit's content view stays first responder.
pub(crate) fn pane_is_focused(pane_focused: bool, modal_open: bool, window_is_key: bool) -> bool {
    pane_focused && !modal_open && window_is_key
}

/// A pane rect (physical pixels) in points, as `(x, y, w, h)`. A
/// non-positive or non-finite scale factor (a window not on a screen yet)
/// is treated as 1 rather than dividing by it.
pub(crate) fn pane_frame_points(rect: Rect, scale_factor: f64) -> (f64, f64, f64, f64) {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    (
        f64::from(rect.x) / scale,
        f64::from(rect.y) / scale,
        f64::from(rect.w) / scale,
        f64::from(rect.h) / scale,
    )
}

/// The viewport row (0-based) the cursor sits on, or `None` when the viewport
/// is scrolled away from it (`AXInsertionPointLineNumber`, spec L2.2).
pub(crate) fn cursor_viewport_row(terminal: &noa_grid::Terminal) -> Option<usize> {
    let screen = terminal.active();
    let row = usize::from(screen.cursor.y) + terminal.viewport_offset();
    (row < usize::from(screen.rows)).then_some(row)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::sync::Weak as ArcWeak;

    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{NSAccessibilityElement, NSResponder, NSView};
    use objc2_foundation::{
        MainThreadMarker, NSArray, NSObject, NSPoint, NSRect, NSSize, NSString,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{
        AxPane, WindowAx, cursor_viewport_row, pane_ax_title, pane_is_focused, search_settled,
    };
    use crate::macos_applescript::{terminal_contents, terminal_selection};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        static NSAccessibilityFocusedUIElementChangedNotification: *const AnyObject;
        static NSAccessibilityTitleChangedNotification: *const AnyObject;
        fn NSAccessibilityPostNotification(element: *mut AnyObject, notification: *const AnyObject);
    }

    pub(crate) struct AxState {
        id: u64,
        /// Frame in the container's (flipped, point) coordinates.
        frame: NSRect,
        focused: bool,
        /// Suppresses `isAccessibilityFocused` while a modal overlay is open.
        modal_open: bool,
        /// The `AXGroup` container: the element's AX parent and the view its
        /// frame is relative to.
        container: Weak<AnyObject>,
        /// Weak, so an AX client holding a closed pane's element does not
        /// keep that pane's terminal and scrollback alive.
        terminal: Option<ArcWeak<parking_lot::Mutex<noa_grid::Terminal>>>,
        status: Option<std::borrow::Cow<'static, str>>,
        search: Option<String>,
    }

    define_class!(
        // SAFETY:
        // - NSView has no subclassing requirements.
        // - `NoaTerminalAxContainer` does not implement `Drop`.
        #[unsafe(super(NSView, NSResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NoaTerminalAxContainer"]
        pub(crate) struct TerminalAxContainer;

        impl TerminalAxContainer {
            /// Never a mouse target: every event falls through to winit's
            /// content view underneath.
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> *mut AnyObject {
                std::ptr::null_mut()
            }

            /// Top-left origin, like winit's content view, so pane rects map
            /// straight across.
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
                NSString::from_str("AXGroup")
            }

            #[unsafe(method_id(accessibilityIdentifier))]
            fn identifier(&self) -> Retained<NSString> {
                NSString::from_str("noa-terminals")
            }
        }
    );

    impl TerminalAxContainer {
        /// A container covering `view`, inserted beneath its other subviews
        /// (overlay cards stay on top).
        fn install(mtm: MainThreadMarker, view: &AnyObject) -> Retained<Self> {
            // SAFETY: main thread; `view` is winit's live content view.
            unsafe {
                let bounds: NSRect = msg_send![view, bounds];
                let this = Self::alloc(mtm).set_ivars(());
                let this: Retained<Self> = msg_send![super(this), initWithFrame: bounds];
                // NSViewWidthSizable | NSViewHeightSizable.
                let _: () = msg_send![&*this, setAutoresizingMask: 2usize | 16usize];
                // NSWindowBelow, relative to nothing: the bottom of the stack.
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
        // - `NoaTerminalAxElement` does not implement `Drop`.
        #[unsafe(super(NSAccessibilityElement, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NoaTerminalAxElement"]
        #[ivars = RefCell<AxState>]
        pub(crate) struct TerminalAxElement;

        impl TerminalAxElement {
            #[unsafe(method(isAccessibilityElement))]
            fn is_accessibility_element(&self) -> bool {
                true
            }

            #[unsafe(method_id(accessibilityRole))]
            fn role(&self) -> Retained<NSString> {
                NSString::from_str("AXTextArea")
            }

            #[unsafe(method_id(accessibilityRoleDescription))]
            fn role_description(&self) -> Retained<NSString> {
                NSString::from_str("terminal")
            }

            #[unsafe(method_id(accessibilityIdentifier))]
            fn identifier(&self) -> Retained<NSString> {
                NSString::from_str(&format!("noa-terminal-{}", self.ivars().borrow().id))
            }

            #[unsafe(method_id(accessibilityTitle))]
            fn title(&self) -> Retained<NSString> {
                let name = self
                    .with_terminal(|terminal| {
                        crate::macos_applescript::terminal_name(
                            &terminal.title,
                            terminal.cwd.as_deref(),
                        )
                    })
                    .unwrap_or_default();
                let (status, search) = {
                    let state = self.ivars().borrow();
                    (state.status.clone(), state.search.clone())
                };
                NSString::from_str(&pane_ax_title(&name, status.as_deref(), search.as_deref()))
            }

            #[unsafe(method_id(accessibilityValue))]
            fn value(&self) -> Retained<NSString> {
                NSString::from_str(&self.contents())
            }

            #[unsafe(method(accessibilityNumberOfCharacters))]
            fn number_of_characters(&self) -> isize {
                self.contents().encode_utf16().count() as isize
            }

            #[unsafe(method_id(accessibilitySelectedText))]
            fn selected_text(&self) -> Retained<NSString> {
                let snapshot = self.with_terminal(|term| term.active().selection_snapshot()).flatten();
                let text = terminal_selection(snapshot);
                NSString::from_str(&text)
            }

            #[unsafe(method(accessibilityInsertionPointLineNumber))]
            fn insertion_point_line_number(&self) -> isize {
                self.with_terminal(cursor_viewport_row)
                    .flatten()
                    .map_or(0, |row| row as isize)
            }

            /// Hide `AXInsertionPointLineNumber` while the cursor is off the
            /// viewport (spec L2.2: no value then).
            #[unsafe(method(isAccessibilitySelectorAllowed:))]
            fn is_selector_allowed(&self, selector: Sel) -> bool {
                selector != sel!(accessibilityInsertionPointLineNumber)
                    || self
                        .with_terminal(|terminal| cursor_viewport_row(terminal).is_some())
                        .unwrap_or(false)
            }

            #[unsafe(method(accessibilityFrame))]
            fn frame(&self) -> NSRect {
                let state = self.ivars().borrow();
                let Some(view) = state.container.load() else {
                    return NSRect::ZERO;
                };
                // SAFETY: `view` is winit's live content view (main thread);
                // `window` may be nil, checked before use.
                unsafe {
                    let in_window: NSRect =
                        msg_send![&*view, convertRect: state.frame, toView: std::ptr::null::<AnyObject>()];
                    let window: *mut AnyObject = msg_send![&*view, window];
                    if window.is_null() {
                        return NSRect::ZERO;
                    }
                    msg_send![window, convertRectToScreen: in_window]
                }
            }

            #[unsafe(method(isAccessibilityFocused))]
            fn is_focused(&self) -> bool {
                self.focused_in_key_window()
            }

            #[unsafe(method_id(accessibilityParent))]
            fn parent(&self) -> Option<Retained<AnyObject>> {
                self.ivars().borrow().container.load()
            }
        }
    );

    impl TerminalAxElement {
        fn new(mtm: MainThreadMarker, state: AxState) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(RefCell::new(state));
            unsafe { msg_send![super(this), init] }
        }

        fn with_terminal<T>(&self, read: impl FnOnce(&noa_grid::Terminal) -> T) -> Option<T> {
            let handle = self.ivars().borrow().terminal.as_ref()?.upgrade()?;
            let terminal = handle.lock();
            Some(read(&terminal))
        }

        fn focused_in_key_window(&self) -> bool {
            let state = self.ivars().borrow();
            if !pane_is_focused(state.focused, state.modal_open, true) {
                return false;
            }
            let Some(view) = state.container.load() else {
                return false;
            };
            // SAFETY: the live container view (main thread); `window` may be
            // nil, checked before use.
            unsafe {
                let window: *mut AnyObject = msg_send![&*view, window];
                let is_key = !window.is_null() && msg_send![window, isKeyWindow];
                pane_is_focused(state.focused, state.modal_open, is_key)
            }
        }

        fn contents(&self) -> String {
            self.with_terminal(terminal_contents).unwrap_or_default()
        }
    }

    fn frame_in_view(pane: &AxPane, scale_factor: f64) -> NSRect {
        let (x, y, w, h) = super::pane_frame_points(pane.rect, scale_factor);
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    /// The tab's content view (winit's `NSView`).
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

    /// Apply `panes` to the window's elements. `false` when the window's view
    /// could not be reached (the caller retries on its next pass).
    pub(super) fn sync(
        ax: &mut WindowAx,
        window: &winit::window::Window,
        scale_factor: f64,
        panes: &[AxPane],
        modal_open: bool,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(view) = content_view(window) else {
            return false;
        };
        let container = ax
            .container
            .get_or_insert_with(|| TerminalAxContainer::install(mtm, &view))
            .clone();
        let container_object: &AnyObject = &container;
        let terminal = |pane: &AxPane| pane.terminal.as_ref().map(std::sync::Arc::downgrade);
        let mut elements = Vec::with_capacity(panes.len());
        for pane in panes {
            let frame = frame_in_view(pane, scale_factor);
            let existing = ax
                .elements
                .iter()
                .find(|(id, _)| *id == pane.id)
                .map(|(_, element)| element.clone());
            let element = match existing {
                Some(element) => {
                    let (retitled, settled_search) = {
                        let state = element.ivars().borrow();
                        let settled = (state.search != pane.search)
                            .then(|| pane.search.as_deref().filter(|s| search_settled(s)))
                            .flatten()
                            .map(str::to_string);
                        (
                            state.status != pane.status || state.search != pane.search,
                            settled,
                        )
                    };
                    {
                        let mut state = element.ivars().borrow_mut();
                        state.frame = frame;
                        state.focused = pane.focused;
                        state.modal_open = modal_open;
                        state.terminal = terminal(pane);
                        state.status = pane.status.clone();
                        state.search = pane.search.clone();
                    }
                    if retitled {
                        // SAFETY: reading AppKit's static notification name.
                        post(&element, unsafe { NSAccessibilityTitleChangedNotification });
                    }
                    // The keyboard stays on the pane while the prompt is
                    // typed into, so a new result is spoken, not only
                    // retitled; "searching" steps are not.
                    if let Some(summary) = settled_search {
                        crate::macos_sidebar_ax::announce(&summary);
                    }
                    element
                }
                None => TerminalAxElement::new(
                    mtm,
                    AxState {
                        id: pane.id,
                        frame,
                        focused: pane.focused,
                        modal_open,
                        container: Weak::new(container_object),
                        terminal: terminal(pane),
                        status: pane.status.clone(),
                        search: pane.search.clone(),
                    },
                ),
            };
            elements.push((pane.id, element));
        }
        let children: Vec<&AnyObject> = elements
            .iter()
            .map(|(_, element)| -> &AnyObject { element })
            .collect();
        let array = NSArray::from_slice(&children);
        // SAFETY: `setAccessibilityChildren:` is NSView's NSAccessibility
        // setter; the array retains every element.
        unsafe {
            let _: () = msg_send![&*container, setAccessibilityChildren: &*array];
        }
        ax.elements = elements;
        true
    }

    /// Post `notification` for `element` (a no-op when AppKit lacks the
    /// constant).
    fn post(element: &TerminalAxElement, notification: *const AnyObject) {
        let ptr = (element as *const TerminalAxElement)
            .cast_mut()
            .cast::<AnyObject>();
        // SAFETY: main thread; `element` is a live `TerminalAxElement` and
        // `notification` is one of AppKit's static notification names.
        unsafe {
            if !notification.is_null() {
                NSAccessibilityPostNotification(ptr, notification);
            }
        }
    }

    pub(super) fn detach(ax: &mut WindowAx) {
        ax.elements.clear();
        if let Some(container) = ax.container.take() {
            // SAFETY: main thread (a tab is torn down or moved there); the
            // container is a live NSView, in a superview or not.
            unsafe {
                let _: () = msg_send![&*container, removeFromSuperview];
            }
        }
    }

    pub(super) fn set_modal_open(ax: &WindowAx, modal_open: bool) {
        for (_, element) in &ax.elements {
            element.ivars().borrow_mut().modal_open = modal_open;
        }
    }

    pub(super) fn post_focus_changed_to_focused_pane(ax: &WindowAx) {
        for (_, element) in &ax.elements {
            if element.focused_in_key_window() {
                let ptr = (&**element as *const TerminalAxElement)
                    .cast_mut()
                    .cast::<AnyObject>();
                // SAFETY: main thread; `element` is a live `TerminalAxElement`
                // and `NSAccessibilityFocusedUIElementChangedNotification` is
                // AppKit's static notification name constant.
                unsafe {
                    if !NSAccessibilityFocusedUIElementChangedNotification.is_null() {
                        NSAccessibilityPostNotification(
                            ptr,
                            NSAccessibilityFocusedUIElementChangedNotification,
                        );
                    }
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // PANE-1: the pane title says who waits (agent state, copy mode) before
    // the search, and the search names its query and match position.
    #[test]
    fn pane_title_carries_state_then_search() {
        assert_eq!(
            ax_status(Some("approval needed"), Some(COPY_MODE_AX_STATE)).as_deref(),
            Some("approval needed, copy mode, output held")
        );
        assert_eq!(ax_status(None, None), None);
        assert_eq!(
            search_ax_summary("foo", "foo", 12, Some(2)),
            "find \u{201C}foo\u{201D}: 3 of 12"
        );
        assert_eq!(
            search_ax_summary("foo", "foo", 0, None),
            "find \u{201C}foo\u{201D}: no matches"
        );
        assert_eq!(search_ax_summary("", "", 0, None), "find");
        assert_eq!(
            pane_ax_title("claude", Some("approval needed"), Some("find")),
            "claude \u{2014} approval needed \u{2014} find"
        );
        assert_eq!(pane_ax_title("", Some("error"), None), "error");
        assert_eq!(pane_ax_title("zsh", None, None), "zsh");
    }

    fn searching(summary: &str) -> AxPane {
        AxPane {
            id: 1,
            rect: Rect::new(0, 0, 10, 10),
            focused: true,
            terminal: None,
            status: None,
            search: Some(summary.to_string()),
        }
    }

    // R-11: a new query or a step from 1 of 12 to 2 of 12 changes the layout
    // the elements are synced against (so the title is re-posted), and the
    // summary follows the typed query, saying when it is not searched yet.
    #[test]
    fn a_search_step_or_a_new_query_resyncs_the_title() {
        let first = search_ax_summary("foo", "foo", 12, Some(0));
        let second = search_ax_summary("foo", "foo", 12, Some(1));
        assert_ne!(
            ax_layout(&[searching(&first)]),
            ax_layout(&[searching(&second)])
        );
        let typing = search_ax_summary("food", "foo", 12, Some(1));
        assert_eq!(typing, "find \u{201C}food\u{201D}: searching");
        assert!(!search_settled(&typing));
        assert!(search_settled(&second));
        assert!(!search_settled(&search_ax_summary("", "", 0, None)));
        assert_ne!(
            ax_layout(&[searching(&second)]),
            ax_layout(&[searching(&typing)])
        );
    }

    #[test]
    fn pane_frame_scale_boundaries() {
        let rect = Rect::new(20, 40, 200, 100);
        // Retina halves pixels into points; 1 is identity.
        assert_eq!(pane_frame_points(rect, 2.0), (10.0, 20.0, 100.0, 50.0));
        assert_eq!(pane_frame_points(rect, 1.0), (20.0, 40.0, 200.0, 100.0));
        // 0, negative and non-finite scales fall back to 1 instead of
        // producing inf/NaN or a mirrored frame.
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                pane_frame_points(rect, scale),
                (20.0, 40.0, 200.0, 100.0),
                "scale {scale}"
            );
        }
    }

    #[test]
    fn insertion_point_row_follows_the_viewport() {
        let mut terminal = noa_grid::Terminal::new(noa_core::GridSize::new(10, 3));
        let mut stream = noa_vt::Stream::new();
        stream.feed(b"a\r\nb\r\nc", &mut terminal);
        // Cursor on the last row (row 2), viewport at the bottom.
        assert_eq!(cursor_viewport_row(&terminal), Some(2));
        // History exists after more lines; scrolling back 1 row pushes the
        // cursor off the bottom edge (row 3 of a 3-row viewport).
        stream.feed(b"\r\nd\r\ne", &mut terminal);
        terminal.scroll_viewport_up(1);
        assert_eq!(cursor_viewport_row(&terminal), None);
        // Still scrolled back by 1, the cursor moved to the top active row
        // shows on viewport row 1.
        stream.feed(b"\x1b[H", &mut terminal);
        assert_eq!(terminal.viewport_offset(), 1);
        assert_eq!(cursor_viewport_row(&terminal), Some(1));
    }

    #[test]
    fn modal_overlay_suppresses_terminal_pane_ax_focus() {
        assert!(pane_is_focused(true, false, true));
        assert!(!pane_is_focused(true, true, true));
        assert!(!pane_is_focused(false, false, true));
        assert!(!pane_is_focused(true, false, false));

        let mut ax = WindowAx::default();
        assert!(!ax.modal_open());
        assert!(!ax.restore_focus_after_modal());
        assert!(ax.set_modal_open(true));
        assert!(ax.modal_open());
        assert!(!ax.set_modal_open(true));
        assert!(ax.restore_focus_after_modal());
        assert!(!ax.modal_open());
        assert!(!ax.restore_focus_after_modal());
    }
}
