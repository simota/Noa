//! The AppKit side: one non-activating `NSPanel`, its cards rebuilt from
//! frames on every change.

use std::cell::RefCell;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, NSObject, Sel};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use super::PermissionCard;
use crate::UserEvent;
use crate::session_store::SessionCardId;

/// Posts to the app's event loop (an `EventLoopProxy` outside tests).
pub(crate) type Post = Box<dyn Fn(UserEvent)>;

const WIDTH: f64 = 480.0;
const PAD: f64 = 14.0;
const GAP: f64 = 12.0;
const TITLE_HEIGHT: f64 = 18.0;
const DETAIL_HEIGHT: f64 = 15.0;
const DIALOG_LINE_HEIGHT: f64 = 14.0;
const BUTTON_HEIGHT: f64 = 28.0;
/// Distance from the screen's top-right corner.
const SCREEN_MARGIN: f64 = 16.0;

/// `NSWindowStyleMask`: titled | closable | utilityWindow | nonactivatingPanel.
const STYLE_MASK: usize = 1 | (1 << 1) | (1 << 4) | (1 << 7);
/// `NSBackingStoreBuffered`.
const BACKING_BUFFERED: usize = 2;
/// `NSFloatingWindowLevel`: above ordinary windows of every app.
const FLOATING_WINDOW_LEVEL: isize = 3;
/// `NSWindowCollectionBehavior`: canJoinAllSpaces | fullScreenAuxiliary.
const COLLECTION_BEHAVIOR: usize = (1 << 0) | (1 << 8);
/// `NSBezelStyleRounded`.
const BEZEL_ROUNDED: usize = 1;
/// `NSLineBreakByTruncatingTail`.
const TRUNCATE_TAIL: usize = 4;

const APPROVE_TITLE: &str = "許可する";
const JUMP_TITLE: &str = "ペインへ移動";
const NO_DIALOG: &str = "許可ダイアログが画面に見えません";

struct Ivars {
    send: Post,
    /// The pane behind each card as last built; a button's tag indexes it.
    panes: RefCell<Vec<SessionCardId>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The delegate and
    // every AppKit object it touches live on the main thread, where winit
    // runs the app.
    #[unsafe(super(NSObject))]
    #[name = "NoaPermissionPanelDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    impl Delegate {
        #[unsafe(method(approve:))]
        fn approve(&self, sender: &AnyObject) {
            if let Some(pane) = self.tagged_pane(sender) {
                (self.ivars().send)(UserEvent::PermissionPanelApprove(pane));
            }
        }

        #[unsafe(method(jump:))]
        fn jump(&self, sender: &AnyObject) {
            if let Some(pane) = self.tagged_pane(sender) {
                (self.ivars().send)(UserEvent::PermissionPanelJump(pane));
            }
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &AnyObject) {
            (self.ivars().send)(UserEvent::PermissionPanelClosed);
        }
    }
);

impl Delegate {
    fn new(send: Post) -> Retained<Self> {
        let allocated = Delegate::alloc().set_ivars(Ivars {
            send,
            panes: RefCell::new(Vec::new()),
        });
        unsafe { msg_send![super(allocated), init] }
    }

    fn tagged_pane(&self, item: &AnyObject) -> Option<SessionCardId> {
        let tag: isize = unsafe { msg_send![item, tag] };
        usize::try_from(tag)
            .ok()
            .and_then(|index| self.ivars().panes.borrow().get(index).copied())
    }
}

fn class(name: &std::ffi::CStr) -> &'static AnyClass {
    AnyClass::get(name).unwrap_or_else(|| panic!("AppKit class {name:?} is unavailable"))
}

fn alloc(name: &std::ffi::CStr) -> Allocated<AnyObject> {
    unsafe { msg_send![class(name), alloc] }
}

fn ns(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn dialog_height(card: &PermissionCard) -> f64 {
    card.dialog.len().max(1) as f64 * DIALOG_LINE_HEIGHT + 4.0
}

fn card_height(card: &PermissionCard) -> f64 {
    TITLE_HEIGHT + DETAIL_HEIGHT + 6.0 + dialog_height(card) + 8.0 + BUTTON_HEIGHT
}

/// The panel's content height for `cards`.
fn content_height(cards: &[PermissionCard]) -> f64 {
    let cards_height: f64 = cards.iter().map(card_height).sum();
    PAD * 2.0 + cards_height + GAP * cards.len().saturating_sub(1) as f64
}

/// The cards' shown height: all of `document_height` when the panel fits
/// on a screen `visible_height` tall (its frame `chrome` taller than its
/// content, with [`SCREEN_MARGIN`] above and below), else what fits, the
/// rest scrolled to.
fn shown_height(document_height: f64, visible_height: f64, chrome: f64) -> f64 {
    document_height.min(visible_height - chrome - 2.0 * SCREEN_MARGIN)
}

/// The waiting panes' panel. Created once and reused; closing it only
/// orders it out.
pub(crate) struct PermissionPanel {
    window: Retained<AnyObject>,
    delegate: Retained<Delegate>,
}

impl PermissionPanel {
    pub(crate) fn new(send: Post) -> Self {
        unsafe {
            let window: Retained<AnyObject> = msg_send![
                alloc(c"NSPanel"),
                initWithContentRect: rect(0.0, 0.0, WIDTH, 100.0),
                styleMask: STYLE_MASK,
                backing: BACKING_BUFFERED,
                defer: false
            ];
            let _: () = msg_send![&*window, setReleasedWhenClosed: false];
            let _: () = msg_send![&*window, setFloatingPanel: true];
            let _: () = msg_send![&*window, setBecomesKeyOnlyIfNeeded: true];
            let _: () = msg_send![&*window, setHidesOnDeactivate: false];
            let _: () = msg_send![&*window, setLevel: FLOATING_WINDOW_LEVEL];
            let _: () = msg_send![&*window, setCollectionBehavior: COLLECTION_BEHAVIOR];
            let delegate = Delegate::new(send);
            let _: () = msg_send![&*window, setDelegate: &*delegate];
            Self { window, delegate }
        }
    }

    /// Show `cards`, rebuilt, in the top-right corner of the main screen,
    /// without making the panel key or activating Noa.
    pub(crate) fn show(&self, cards: &[PermissionCard]) {
        self.delegate
            .ivars()
            .panes
            .replace(cards.iter().map(|card| card.id).collect());
        let document_height = content_height(cards);
        unsafe {
            let title = format!("許可待ち · {}", cards.len());
            let _: () = msg_send![&*self.window, setTitle: &*ns(&title)];
            let screen: *mut AnyObject = msg_send![class(c"NSScreen"), mainScreen];
            let visible: Option<NSRect> =
                (!screen.is_null()).then(|| msg_send![screen, visibleFrame]);
            let unit: NSRect = msg_send![
                &*self.window,
                frameRectForContentRect: rect(0.0, 0.0, WIDTH, 0.0)
            ];
            let height = match visible {
                Some(visible) => {
                    shown_height(document_height, visible.size.height, unit.size.height)
                }
                None => document_height,
            };

            let scroll: Retained<AnyObject> = msg_send![
                alloc(c"NSScrollView"),
                initWithFrame: rect(0.0, 0.0, WIDTH, height)
            ];
            let _: () = msg_send![&*scroll, setHasVerticalScroller: true];
            let _: () = msg_send![&*scroll, setDrawsBackground: false];
            let document: Retained<AnyObject> = msg_send![
                alloc(c"NSView"),
                initWithFrame: rect(0.0, 0.0, WIDTH, document_height)
            ];
            let mut top = document_height - PAD;
            for (index, card) in cards.iter().enumerate() {
                top = self.add_card(Retained::as_ptr(&document).cast_mut(), card, index, top) - GAP;
            }
            let _: () = msg_send![&*scroll, setDocumentView: &*document];
            let _: () = msg_send![&*document, scrollPoint: NSPoint::new(0.0, document_height)];
            let _: () = msg_send![&*self.window, setContentView: &*scroll];

            let frame: NSRect = msg_send![
                &*self.window,
                frameRectForContentRect: rect(0.0, 0.0, WIDTH, height)
            ];
            let origin = match visible {
                Some(visible) => NSPoint::new(
                    visible.origin.x + visible.size.width - frame.size.width - SCREEN_MARGIN,
                    visible.origin.y + visible.size.height - frame.size.height - SCREEN_MARGIN,
                ),
                None => NSPoint::new(0.0, 0.0),
            };
            let _: () = msg_send![
                &*self.window,
                setFrame: NSRect::new(origin, frame.size),
                display: true
            ];
            let _: () = msg_send![&*self.window, orderFrontRegardless];
        }
    }

    pub(crate) fn hide(&self) {
        unsafe {
            let _: () = msg_send![&*self.window, orderOut: std::ptr::null::<AnyObject>()];
        }
    }

    pub(crate) fn is_visible(&self) -> bool {
        unsafe { msg_send![&*self.window, isVisible] }
    }

    /// Lays one card out below `top` and returns its bottom edge.
    unsafe fn add_card(
        &self,
        content: *mut AnyObject,
        card: &PermissionCard,
        index: usize,
        top: f64,
    ) -> f64 {
        let width = WIDTH - PAD * 2.0;
        unsafe {
            let bold: *mut AnyObject = msg_send![class(c"NSFont"), boldSystemFontOfSize: 13.0f64];
            let small: *mut AnyObject = msg_send![class(c"NSFont"), systemFontOfSize: 11.0f64];
            let mono: *mut AnyObject = msg_send![
                class(c"NSFont"),
                monospacedSystemFontOfSize: 11.0f64,
                weight: 0.0f64
            ];
            let dim: *mut AnyObject = msg_send![class(c"NSColor"), secondaryLabelColor];

            let mut y = top - TITLE_HEIGHT;
            add_label(
                content,
                &card.title,
                rect(PAD, y, width, TITLE_HEIGHT),
                bold,
                None,
            );
            y -= DETAIL_HEIGHT;
            add_label(
                content,
                &card.detail,
                rect(PAD, y, width, DETAIL_HEIGHT),
                small,
                Some(dim),
            );
            let dialog_height = dialog_height(card);
            y -= 6.0 + dialog_height;
            let frame = rect(PAD, y, width, dialog_height);
            if card.dialog.is_empty() {
                add_label(content, NO_DIALOG, frame, small, Some(dim));
            } else {
                add_label(content, &card.dialog.join("\n"), frame, mono, None);
            }
            y -= 8.0 + BUTTON_HEIGHT;
            let mut x = PAD;
            if card.approvable {
                x += self.add_button(content, APPROVE_TITLE, sel!(approve:), index, x, y) + 8.0;
            }
            self.add_button(content, JUMP_TITLE, sel!(jump:), index, x, y);
            y
        }
    }

    /// Adds a button at (`x`, `y`) and returns its width.
    unsafe fn add_button(
        &self,
        content: *mut AnyObject,
        title: &str,
        action: Sel,
        index: usize,
        x: f64,
        y: f64,
    ) -> f64 {
        unsafe {
            let button: *mut AnyObject = msg_send![
                class(c"NSButton"),
                buttonWithTitle: &*ns(title),
                target: &*self.delegate,
                action: action
            ];
            let _: () = msg_send![button, setBezelStyle: BEZEL_ROUNDED];
            let _: () = msg_send![button, setTag: index as isize];
            let _: () = msg_send![button, sizeToFit];
            let size: NSRect = msg_send![button, frame];
            let width = size.size.width.max(110.0);
            let _: () = msg_send![button, setFrame: rect(x, y, width, BUTTON_HEIGHT)];
            let _: () = msg_send![content, addSubview: button];
            width
        }
    }
}

/// Adds a non-editable label; text past the frame's lines is truncated.
unsafe fn add_label(
    content: *mut AnyObject,
    text: &str,
    frame: NSRect,
    font: *mut AnyObject,
    color: Option<*mut AnyObject>,
) {
    unsafe {
        let label: *mut AnyObject = msg_send![class(c"NSTextField"), labelWithString: &*ns(text)];
        let _: () = msg_send![label, setFont: font];
        if let Some(color) = color {
            let _: () = msg_send![label, setTextColor: color];
        }
        let _: () = msg_send![label, setLineBreakMode: TRUNCATE_TAIL];
        let _: () = msg_send![label, setFrame: frame];
        let _: () = msg_send![content, addSubview: label];
    }
}

impl Drop for PermissionPanel {
    fn drop(&mut self) {
        unsafe {
            let nil = std::ptr::null::<AnyObject>();
            let _: () = msg_send![&*self.window, setDelegate: nil];
            let _: () = msg_send![&*self.window, orderOut: nil];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_store::SessionWindowId;
    use crate::split_tree::PaneId;

    fn card(pane: u64) -> PermissionCard {
        PermissionCard {
            id: SessionCardId::new(SessionWindowId(1), PaneId::new(pane)),
            title: "api · claude".to_string(),
            detail: "main · ~/src/api".to_string(),
            dialog: vec![" Bash command".to_string(), " ❯ 1. Yes".to_string()],
            approvable: true,
        }
    }

    /// How many pixel rows of the lower half of a dialog label sized for
    /// `rows` rows carry ink once AppKit draws it, made the way the card
    /// makes its dialog label.
    fn inked_rows_in_lower_half(rows: &[&str]) -> usize {
        let card = PermissionCard {
            dialog: rows.iter().map(|row| row.to_string()).collect(),
            ..card(1)
        };
        let height = dialog_height(&card);
        unsafe {
            let content: Retained<AnyObject> = msg_send![
                alloc(c"NSView"),
                initWithFrame: rect(0.0, 0.0, WIDTH, height)
            ];
            let mono: *mut AnyObject = msg_send![
                class(c"NSFont"),
                monospacedSystemFontOfSize: 11.0f64,
                weight: 0.0f64
            ];
            let frame = rect(0.0, 0.0, WIDTH, height);
            add_label(
                Retained::as_ptr(&content).cast_mut(),
                &card.dialog.join("\n"),
                frame,
                mono,
                None,
            );
            let views: Retained<AnyObject> = msg_send![&*content, subviews];
            let label: *mut AnyObject = msg_send![&*views, lastObject];
            let bounds: NSRect = msg_send![label, bounds];
            let bitmap: Retained<AnyObject> =
                msg_send![label, bitmapImageRepForCachingDisplayInRect: bounds];
            let _: () = msg_send![label, cacheDisplayInRect: bounds, toBitmapImageRep: &*bitmap];
            let width: isize = msg_send![&*bitmap, pixelsWide];
            let pixels: isize = msg_send![&*bitmap, pixelsHigh];
            (pixels / 2..pixels)
                .filter(|&y| {
                    (0..width).any(|x| {
                        let color: *mut AnyObject = msg_send![&*bitmap, colorAtX: x, y: y];
                        let alpha: f64 = msg_send![color, alphaComponent];
                        alpha > 0.3
                    })
                })
                .count()
        }
    }

    // A review read `labelWithString:` as single-line; drawn, a label made
    // this way shows every row of the dialog (a label forced to one line
    // leaves the lower half blank and fails this).
    #[test]
    fn a_dialog_label_draws_every_row() {
        assert!(inked_rows_in_lower_half(&[" Bash command", "   ls", " ❯ 1. Yes"]) > 0);
    }

    // Review finding: four waiting panes with long dialogs made the panel
    // taller than the screen, its lower cards and their buttons below it.
    #[test]
    fn many_waiting_panes_stay_on_a_short_screen() {
        let tall = PermissionCard {
            dialog: vec!["row".to_string(); super::super::MAX_DIALOG_LINES + 1],
            ..card(1)
        };
        let cards = vec![tall; 4];
        let visible_height = 900.0;
        let chrome = 22.0;
        let height = shown_height(content_height(&cards), visible_height, chrome) + chrome;
        assert!(
            height <= visible_height - 2.0 * SCREEN_MARGIN,
            "panel content {height} on a {visible_height} screen"
        );
    }

    #[test]
    fn a_panel_that_fits_shows_every_card_unscrolled() {
        let height = content_height(&[card(1)]);
        assert_eq!(shown_height(height, 900.0, 22.0), height);
    }

    #[test]
    fn the_panel_grows_with_each_card_and_its_dialog() {
        let one = content_height(&[card(1)]);
        let two = content_height(&[card(1), card(2)]);
        assert_eq!(two - one, card_height(&card(2)) + GAP);
        let mut long = card(3);
        long.dialog = vec!["row".to_string(); 5];
        assert_eq!(
            card_height(&long) - card_height(&card(3)),
            3.0 * DIALOG_LINE_HEIGHT
        );
    }

    #[test]
    fn a_card_without_a_dialog_keeps_one_line_for_the_notice() {
        let mut blank = card(1);
        blank.dialog.clear();
        assert_eq!(dialog_height(&blank), DIALOG_LINE_HEIGHT + 4.0);
    }
}
