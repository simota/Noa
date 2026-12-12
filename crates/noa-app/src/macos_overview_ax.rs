//! The tab overview in the macOS accessibility tree (PANE-1). The overview
//! is drawn only into a GPU texture over its host window, so without this
//! VoiceOver finds nothing while it is up. The host window gets an `AXList`
//! named "Tab Overview" with one `AXButton` per tile on the page: its label
//! carries the tab's number, title and state word (who waits on the person
//! first), the selected tile is selected, and pressing it goes to that tab
//! as Return does. Like the terminal elements, the container never takes
//! mouse events.

use crate::split_tree::Rect;

/// One tile as the accessibility tree shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AxTile {
    pub(crate) tab: winit::window::WindowId,
    pub(crate) label: String,
    pub(crate) selected: bool,
    /// Physical-pixel rect relative to the content view's top-left.
    pub(crate) rect: Rect,
}

/// The overview elements of one host window: none while it is hidden.
#[derive(Default)]
pub(crate) struct OverviewAx {
    shown: Vec<AxTile>,
    scale_factor: f64,
    #[cfg(target_os = "macos")]
    imp: Option<imp::Elements>,
}

impl OverviewAx {
    /// Bring the window's overview elements in line with `tiles` (empty
    /// when the overview is hidden). Cheap when nothing changed.
    pub(crate) fn sync(
        &mut self,
        window: &winit::window::Window,
        scale_factor: f64,
        tiles: Vec<AxTile>,
        press: &winit::event_loop::EventLoopProxy<crate::events::UserEvent>,
    ) {
        if tiles == self.shown && scale_factor == self.scale_factor {
            return;
        }
        #[cfg(target_os = "macos")]
        let synced = imp::sync(&mut self.imp, window, scale_factor, &tiles, press);
        #[cfg(not(target_os = "macos"))]
        let synced = {
            let _ = (window, press);
            true
        };
        if synced {
            self.shown = tiles;
            self.scale_factor = scale_factor;
        }
    }
}

/// A tile's spoken label: its number on the page (what ⌘N picks), the
/// tab's title, then its state word when it has one.
pub(crate) fn tile_label(number: usize, title: &str, state: Option<&str>) -> String {
    let title = if title.trim().is_empty() {
        "untitled"
    } else {
        title
    };
    match state {
        Some(state) => format!("Tab {number}: {title}, {state}"),
        None => format!("Tab {number}: {title}"),
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;

    use objc2::rc::{Retained, Weak};
    use objc2::runtime::AnyObject;
    use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSAccessibilityElement, NSResponder, NSView};
    use objc2_foundation::{
        MainThreadMarker, NSArray, NSObject, NSPoint, NSRect, NSSize, NSString,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::event_loop::EventLoopProxy;

    use super::AxTile;
    use crate::events::UserEvent;

    pub(crate) struct TileState {
        label: String,
        selected: bool,
        /// Frame in the container's (flipped, point) coordinates.
        frame: NSRect,
        tab: winit::window::WindowId,
        container: Weak<AnyObject>,
        proxy: EventLoopProxy<UserEvent>,
    }

    define_class!(
        // SAFETY:
        // - NSView has no subclassing requirements.
        // - `NoaOverviewAxContainer` does not implement `Drop`.
        #[unsafe(super(NSView, NSResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NoaOverviewAxContainer"]
        pub(crate) struct OverviewAxContainer;

        impl OverviewAxContainer {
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

            #[unsafe(method_id(accessibilityRole))]
            fn role(&self) -> Retained<NSString> {
                NSString::from_str("AXList")
            }

            #[unsafe(method_id(accessibilityLabel))]
            fn label(&self) -> Retained<NSString> {
                NSString::from_str("Tab Overview")
            }

            #[unsafe(method_id(accessibilityIdentifier))]
            fn identifier(&self) -> Retained<NSString> {
                NSString::from_str("noa-tab-overview")
            }
        }
    );

    impl OverviewAxContainer {
        /// A container covering `view`, above the terminal elements' own
        /// container, so the overview is what the tree shows while it is up.
        fn install(mtm: MainThreadMarker, view: &AnyObject) -> Retained<Self> {
            // SAFETY: main thread; `view` is winit's live content view.
            unsafe {
                let bounds: NSRect = msg_send![view, bounds];
                let this = Self::alloc(mtm).set_ivars(());
                let this: Retained<Self> = msg_send![super(this), initWithFrame: bounds];
                // NSViewWidthSizable | NSViewHeightSizable.
                let _: () = msg_send![&*this, setAutoresizingMask: 2usize | 16usize];
                let _: () = msg_send![view, addSubview: &*this];
                this
            }
        }
    }

    define_class!(
        // SAFETY:
        // - NSAccessibilityElement has no subclassing requirements.
        // - `NoaOverviewAxTile` does not implement `Drop`.
        #[unsafe(super(NSAccessibilityElement, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NoaOverviewAxTile"]
        #[ivars = RefCell<TileState>]
        pub(crate) struct OverviewAxTile;

        impl OverviewAxTile {
            #[unsafe(method(isAccessibilityElement))]
            fn is_accessibility_element(&self) -> bool {
                true
            }

            #[unsafe(method_id(accessibilityRole))]
            fn role(&self) -> Retained<NSString> {
                NSString::from_str("AXButton")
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
                state
                    .proxy
                    .send_event(UserEvent::OverviewTilePressed(state.tab))
                    .is_ok()
            }

            #[unsafe(method(accessibilityFrame))]
            fn frame(&self) -> NSRect {
                let state = self.ivars().borrow();
                let Some(view) = state.container.load() else {
                    return NSRect::ZERO;
                };
                // SAFETY: the live container view (main thread); `window`
                // may be nil, checked before use.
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

            #[unsafe(method_id(accessibilityParent))]
            fn parent(&self) -> Option<Retained<AnyObject>> {
                self.ivars().borrow().container.load()
            }
        }
    );

    impl OverviewAxTile {
        fn new(mtm: MainThreadMarker, state: TileState) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(RefCell::new(state));
            unsafe { msg_send![super(this), init] }
        }
    }

    pub(crate) struct Elements {
        container: Retained<OverviewAxContainer>,
        tiles: Vec<Retained<OverviewAxTile>>,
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

    /// Rebuild the window's tiles from `tiles`. `false` when the window's
    /// view could not be reached (the caller retries on its next pass).
    pub(super) fn sync(
        elements: &mut Option<Elements>,
        window: &winit::window::Window,
        scale_factor: f64,
        tiles: &[AxTile],
        proxy: &EventLoopProxy<UserEvent>,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(view) = content_view(window) else {
            return false;
        };
        let elements = elements.get_or_insert_with(|| Elements {
            container: OverviewAxContainer::install(mtm, &view),
            tiles: Vec::new(),
        });
        let container_object: &AnyObject = &elements.container;
        let built: Vec<Retained<OverviewAxTile>> = tiles
            .iter()
            .map(|tile| {
                let (x, y, w, h) =
                    crate::macos_accessibility::pane_frame_points(tile.rect, scale_factor);
                OverviewAxTile::new(
                    mtm,
                    TileState {
                        label: tile.label.clone(),
                        selected: tile.selected,
                        frame: NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)),
                        tab: tile.tab,
                        container: Weak::new(container_object),
                        proxy: proxy.clone(),
                    },
                )
            })
            .collect();
        let children: Vec<&AnyObject> = built.iter().map(|tile| -> &AnyObject { tile }).collect();
        let array = NSArray::from_slice(&children);
        // SAFETY: NSView's NSAccessibility setters, on the main thread; the
        // array retains every element. A hidden overview leaves the list
        // empty and out of the tree.
        unsafe {
            let _: () = msg_send![&*elements.container, setAccessibilityChildren: &*array];
            let _: () = msg_send![
                &*elements.container,
                setAccessibilityElement: !tiles.is_empty()
            ];
        }
        elements.tiles = built;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // PANE-1: a tile reads as its number, the tab's title and, when it has
    // one, its state word, so VoiceOver can find the tab that waits.
    #[test]
    fn a_tile_label_names_the_tab_and_its_state() {
        assert_eq!(
            tile_label(2, "api-refactor", Some("approval needed")),
            "Tab 2: api-refactor, approval needed"
        );
        assert_eq!(tile_label(1, "zsh", None), "Tab 1: zsh");
        assert_eq!(
            tile_label(3, " ", Some("running")),
            "Tab 3: untitled, running"
        );
    }
}
