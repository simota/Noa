use crate::macos_overlay::model::{
    ModalAxActions, OverlayColors, PaneRectPt, ProcessMonitorViewModel, SETTINGS_DESCRIPTION_H,
    SETTINGS_FOOTER_H, SETTINGS_ROW_H, SETTINGS_SEARCH_H, SETTINGS_SEARCH_TOP, SETTINGS_TOP,
    THEME_FILTER_TOP, THEME_LIST_TOP, THEME_ROW_H, ThemeSettingsLayout, ThemeSettingsViewModel,
    format_ax_item, overlay_scroll_window, process_monitor_row_ax_label, theme_row_ax_label,
};
use crate::macos_overlay::model::{
    PALETTE_FOOTER_H, SETTINGS_CUE_W, SETTINGS_ERROR_H, THEME_SETTINGS_NARROW_W, settings_columns,
    settings_row_ax_label, theme_settings_card_w,
};
use crate::theme_settings::{CURRENT_THEME_NOTE, GLASS_MANAGED_NOTE, INVALID_VALUE_NOTE};
use crate::theme_settings::{Liveness, SettingsListItem, ThemeSettingsMode, settings_list_window};
use noa_render::{CommandPaletteSnapshot, ConfirmDialogSnapshot, PaletteRow};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSPoint, NSRange, NSRect, NSSize, NSString};
use winit::window::Window;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    static NSAccessibilityFocusedUIElementChangedNotification: *const AnyObject;
    static NSAccessibilityLayoutChangedNotification: *const AnyObject;
    static NSAccessibilityAnnouncementRequestedNotification: *const AnyObject;
    static NSAccessibilityAnnouncementKey: *const AnyObject;
    static NSAccessibilityPriorityKey: *const AnyObject;
    static NSAccessibilityGroupRole: *const AnyObject;
    static NSAccessibilityDialogSubrole: *const AnyObject;
    static NSAccessibilityTextFieldRole: *const AnyObject;
    static NSAccessibilityRowRole: *const AnyObject;

    fn NSAccessibilityPostNotification(element: *mut AnyObject, notification: *const AnyObject);
    fn NSAccessibilityPostNotificationWithUserInfo(
        element: *mut AnyObject,
        notification: *const AnyObject,
        user_info: *mut AnyObject,
    );
}

// `NSAccessibilityPriorityLevel` (AppKit/NSAccessibilityConstants.h).
const AX_PRIORITY_MEDIUM: isize = 50;
const AX_PRIORITY_HIGH: isize = 90;

// NSVisualEffectView constants (ABI-stable enum values).
const MATERIAL_POPOVER: isize = 6;
const MATERIAL_HUD_WINDOW: isize = 13;
const BLENDING_WITHIN_WINDOW: isize = 1;
const STATE_ACTIVE: isize = 1;
// NSTextAlignment (macOS values: left is 0, right is 1, center is 2).
const ALIGN_LEFT: isize = 0;
const ALIGN_RIGHT: isize = 1;
const ALIGN_CENTER: isize = 2;
// NSLineBreakMode: byWordWrapping, byTruncatingHead, byTruncatingTail.
const WORD_WRAP: usize = 0;
const TRUNCATE_HEAD: usize = 3;
const TRUNCATE_TAIL: usize = 4;
// NSFontWeight (CGFloat constants from NSFontDescriptor.h).
const WEIGHT_REGULAR: f64 = 0.0;
const WEIGHT_MEDIUM: f64 = 0.23;
const WEIGHT_SEMIBOLD: f64 = 0.3;

const ID_PALETTE: &str = "noa.native-overlay.palette";
const ID_THEME: &str = "noa.native-overlay.theme-settings";
const ID_PROCESS_MONITOR: &str = "noa.native-overlay.process-monitor";
const ID_CONFIRM: &str = "noa.native-overlay.confirm";
const ID_TITLE_PROMPT: &str = "noa.native-overlay.title-prompt";
const ID_TOAST: &str = "noa.native-overlay.toast";
const ID_SCRATCH_BADGE: &str = "noa.native-overlay.scratch-badge";
const ID_CHILD_EXITED: &str = "noa.native-overlay.child-exited";

/// Modal overlay identifiers in focus-fallback priority order (confirm and
/// title prompt sit above the workspace overlays).
const MODAL_OVERLAY_IDS: &[&str] = &[
    ID_CONFIRM,
    ID_TITLE_PROMPT,
    ID_PALETTE,
    ID_THEME,
    ID_PROCESS_MONITOR,
];

/// Palette metrics (points). The widths/row heights the IME caret anchor
/// also needs live in `model.rs` so the two can't drift.
use crate::macos_overlay::model::{
    CARD_PAD_H, ChildExitedBar, ENTRY_ROW_H, HEADER_ROW_H, LIST_PAD_V, PaletteCardLayout,
    QUERY_ROW_H, TITLE_PROMPT_H, TITLE_PROMPT_WIDTH,
};
const CARD_RADIUS: f64 = 12.0;
const PALETTE_TITLE_FONT: f64 = 13.0;
const SCRIM_ALPHA: f64 = 0.25;

/// Balance a `+1` (alloc/init) object that a superview now retains:
/// adopting it into a dropped [`Retained`] performs the release the
/// `msg_send!` macro (correctly) refuses to express.
unsafe fn release_owned(obj: *mut AnyObject) {
    if !obj.is_null() {
        let _ = unsafe { Retained::from_raw(obj) };
    }
}

/// The winit content view (`NSView`) for `window`, or null.
fn content_view(window: &Window) -> *mut AnyObject {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = window.window_handle() else {
        return std::ptr::null_mut();
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return std::ptr::null_mut();
    };
    appkit.ns_view.as_ptr().cast::<AnyObject>()
}

/// The subview of `view` carrying `identifier`, or null.
///
/// SAFETY (all helpers below): `view` is winit's live `NSView` and every
/// call happens on the main thread (the redraw path); every selector is
/// documented AppKit API and every object pointer is nil-checked.
unsafe fn find_subview(view: *mut AnyObject, identifier: &str) -> *mut AnyObject {
    let identifier = NSString::from_str(identifier);
    unsafe {
        let subviews: *mut AnyObject = msg_send![view, subviews];
        if subviews.is_null() {
            return std::ptr::null_mut();
        }
        let count: usize = msg_send![subviews, count];
        for i in 0..count {
            let subview: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            if subview.is_null() {
                continue;
            }
            let ident: *mut AnyObject = msg_send![subview, identifier];
            if !ident.is_null() {
                let same: bool = msg_send![ident, isEqualToString: &*identifier];
                if same {
                    return subview;
                }
            }
        }
        std::ptr::null_mut()
    }
}

/// Remove the subview of `view` carrying `identifier`, if present.
unsafe fn remove_subview(view: *mut AnyObject, identifier: &str) {
    unsafe {
        let subview = find_subview(view, identifier);
        if !subview.is_null() {
            let _: () = msg_send![subview, removeFromSuperview];
        }
    }
}

unsafe fn post_ax_notification(element: *mut AnyObject, notification: *const AnyObject) {
    if !element.is_null() && !notification.is_null() {
        unsafe {
            NSAccessibilityPostNotification(element, notification);
        }
    }
}

/// Ask VoiceOver (or any active AX client) to speak `text`. Posted on
/// `NSApp` per `NSAccessibilityConstants.h`, falling back to
/// `fallback_element` if `sharedApplication` is unavailable.
unsafe fn post_ax_announcement(fallback_element: *mut AnyObject, text: &str, high_priority: bool) {
    if text.is_empty() {
        return;
    }
    unsafe {
        if NSAccessibilityAnnouncementRequestedNotification.is_null()
            || NSAccessibilityAnnouncementKey.is_null()
            || NSAccessibilityPriorityKey.is_null()
        {
            return;
        }
        let (Some(dict_class), Some(num_class)) = (
            AnyClass::get(c"NSMutableDictionary"),
            AnyClass::get(c"NSNumber"),
        ) else {
            return;
        };
        let dict: *mut AnyObject = msg_send![dict_class, dictionary];
        if dict.is_null() {
            return;
        }
        let text_ns = NSString::from_str(text);
        let priority = if high_priority {
            AX_PRIORITY_HIGH
        } else {
            AX_PRIORITY_MEDIUM
        };
        let prio_ns: *mut AnyObject = msg_send![num_class, numberWithInteger: priority];
        if prio_ns.is_null() {
            return;
        }
        let _: () = msg_send![dict, setObject: &*text_ns, forKey: NSAccessibilityAnnouncementKey];
        let _: () = msg_send![dict, setObject: prio_ns, forKey: NSAccessibilityPriorityKey];
        let target = AnyClass::get(c"NSApplication")
            .map(|cls| -> *mut AnyObject { msg_send![cls, sharedApplication] })
            .filter(|app| !app.is_null())
            .unwrap_or(fallback_element);
        if !target.is_null() {
            NSAccessibilityPostNotificationWithUserInfo(
                target,
                NSAccessibilityAnnouncementRequestedNotification,
                dict,
            );
        }
    }
}

/// Expose a modal overlay root as an `AXGroup` / `AXDialog` modal container
/// with `label` as its accessible name and title.
unsafe fn apply_modal_ax(root: *mut AnyObject, label: &str) {
    if root.is_null() {
        return;
    }
    unsafe {
        let _: () = msg_send![root, setAccessibilityElement: true];
        if !NSAccessibilityGroupRole.is_null() {
            let _: () = msg_send![root, setAccessibilityRole: NSAccessibilityGroupRole];
        }
        if !NSAccessibilityDialogSubrole.is_null() {
            let _: () = msg_send![root, setAccessibilitySubrole: NSAccessibilityDialogSubrole];
        }
        let _: () = msg_send![root, setAccessibilityModal: true];
        let label_ns = NSString::from_str(label);
        let _: () = msg_send![root, setAccessibilityLabel: &*label_ns];
        let _: () = msg_send![root, setAccessibilityTitle: &*label_ns];
    }
}

/// Expose a display-only input label (`NSTextField`) as an `AXTextField`
/// carrying the clean `value` (without the visual caret glyph) on both the
/// control and its cell.
unsafe fn apply_text_field_ax(
    field: *mut AnyObject,
    label: &str,
    value: &str,
    placeholder: Option<&str>,
) {
    if field.is_null() {
        return;
    }
    unsafe {
        let _: () = msg_send![field, setAccessibilityElement: true];
        if !NSAccessibilityTextFieldRole.is_null() {
            let _: () = msg_send![field, setAccessibilityRole: NSAccessibilityTextFieldRole];
        }
        let label_ns = NSString::from_str(label);
        let _: () = msg_send![field, setAccessibilityLabel: &*label_ns];
        let value_ns = NSString::from_str(value);
        let _: () = msg_send![field, setAccessibilityValue: &*value_ns];
        if let Some(placeholder) = placeholder {
            let placeholder_ns = NSString::from_str(placeholder);
            let _: () = msg_send![field, setAccessibilityPlaceholderValue: &*placeholder_ns];
        }
        let cell: *mut AnyObject = msg_send![field, cell];
        if !cell.is_null() {
            if !NSAccessibilityTextFieldRole.is_null() {
                let _: () = msg_send![cell, setAccessibilityRole: NSAccessibilityTextFieldRole];
            }
            let _: () = msg_send![cell, setAccessibilityValue: &*value_ns];
            if let Some(placeholder) = placeholder {
                let placeholder_ns = NSString::from_str(placeholder);
                let _: () = msg_send![cell, setAccessibilityPlaceholderValue: &*placeholder_ns];
            }
        }
    }
}

/// A layer-backed `NSView` representing one selectable list row (`AXRow`
/// with `AXSelected` and an accessible label).
unsafe fn make_ax_row(frame: NSRect, label: &str, selected: bool) -> *mut AnyObject {
    unsafe {
        let row = make_view(frame);
        if row.is_null() {
            return row;
        }
        let _: () = msg_send![row, setAccessibilityElement: true];
        if !NSAccessibilityRowRole.is_null() {
            let _: () = msg_send![row, setAccessibilityRole: NSAccessibilityRowRole];
        }
        let label_ns = NSString::from_str(label);
        let _: () = msg_send![row, setAccessibilityLabel: &*label_ns];
        let _: () = msg_send![row, setAccessibilitySelected: selected];
        row
    }
}

/// Mark `root` as the AX-focused modal in `view` (clearing `AXFocused` on
/// any lower modal) and post `AXFocusedUIElementChanged`.
unsafe fn focus_modal_root(view: *mut AnyObject, root: *mut AnyObject) {
    if root.is_null() {
        return;
    }
    unsafe {
        for &id in MODAL_OVERLAY_IDS {
            let other = find_subview(view, id);
            if !other.is_null() && other != root {
                let _: () = msg_send![other, setAccessibilityFocused: false];
            }
        }
        let _: () = msg_send![root, setAccessibilityFocused: true];
        post_ax_notification(root, NSAccessibilityFocusedUIElementChangedNotification);
    }
}

/// Apply the accessibility notifications planned for a mounted modal card.
unsafe fn apply_modal_ax_actions(
    view: *mut AnyObject,
    root: *mut AnyObject,
    actions: &ModalAxActions,
) {
    unsafe {
        if actions.layout_changed {
            post_ax_notification(view, NSAccessibilityLayoutChangedNotification);
        }
        if actions.focus_modal {
            focus_modal_root(view, root);
        }
        if let Some((text, high_priority)) = &actions.announcement {
            post_ax_announcement(root, text, *high_priority);
        }
    }
}

/// Remove a modal subview, notify AX clients of the layout change, and if
/// another modal remains mounted underneath, move AX focus to it.
unsafe fn remove_modal_subview(view: *mut AnyObject, identifier: &str, actions: &ModalAxActions) {
    unsafe {
        let subview = find_subview(view, identifier);
        if !subview.is_null() {
            let _: () = msg_send![subview, setAccessibilityFocused: false];
            let _: () = msg_send![subview, removeFromSuperview];
        }
        if actions.layout_changed {
            post_ax_notification(view, NSAccessibilityLayoutChangedNotification);
        }
        if !subview.is_null() {
            for &id in MODAL_OVERLAY_IDS {
                let remaining = find_subview(view, id);
                if !remaining.is_null() {
                    focus_modal_root(view, remaining);
                    break;
                }
            }
        }
    }
}

/// `view`'s first subview, or null. Used to walk the fixed `root -> host ->
/// effect -> wash` chain a persistent card is built from.
unsafe fn first_subview(view: *mut AnyObject) -> *mut AnyObject {
    unsafe {
        if view.is_null() {
            return std::ptr::null_mut();
        }
        let subviews: *mut AnyObject = msg_send![view, subviews];
        if subviews.is_null() {
            return std::ptr::null_mut();
        }
        let count: usize = msg_send![subviews, count];
        if count == 0 {
            return std::ptr::null_mut();
        }
        msg_send![subviews, objectAtIndex: 0usize]
    }
}

/// Strip every content subview added to `effect` after the persistent color
/// wash (always index 0 — see [`make_card`]), leaving the blur view and its
/// wash mounted. Content-only syncs call this instead of tearing the card
/// down, so the `NSVisualEffectView` never re-materializes.
unsafe fn clear_content_subviews(effect: *mut AnyObject) {
    unsafe {
        let subviews: *mut AnyObject = msg_send![effect, subviews];
        if subviews.is_null() {
            return;
        }
        let count: usize = msg_send![subviews, count];
        // Snapshot the pointers first: removeFromSuperview mutates the live
        // `subviews` array out from under an in-progress index walk.
        let children: Vec<*mut AnyObject> = (0..count)
            .map(|i| msg_send![subviews, objectAtIndex: i])
            .collect();
        for child in children.into_iter().skip(1) {
            if !child.is_null() {
                let _: () = msg_send![child, removeFromSuperview];
            }
        }
    }
}

/// `rect` (top-left-origin points) converted to `view`'s coordinate
/// space. winit's view is flipped (top-left origin), but query instead of
/// assuming.
unsafe fn frame_in_view(view: *mut AnyObject, rect: PaneRectPt) -> NSRect {
    let flipped: bool = unsafe { msg_send![view, isFlipped] };
    let bounds: NSRect = unsafe { msg_send![view, bounds] };
    let y = if flipped {
        rect.y
    } else {
        bounds.size.height - rect.y - rect.h
    };
    NSRect::new(NSPoint::new(rect.x, y), NSSize::new(rect.w, rect.h))
}

/// A y coordinate `top` points below the top edge of an unflipped parent
/// of height `parent_h`, for a child of height `h`.
fn from_top(parent_h: f64, top: f64, h: f64) -> f64 {
    parent_h - top - h
}

unsafe fn ns_color(rgba: [f32; 4], alpha_scale: f64) -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSColor") else {
        return std::ptr::null_mut();
    };
    unsafe {
        msg_send![
            class,
            colorWithSRGBRed: rgba[0] as f64,
            green: rgba[1] as f64,
            blue: rgba[2] as f64,
            alpha: rgba[3] as f64 * alpha_scale,
        ]
    }
}

unsafe fn system_font(size: f64, weight: f64) -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSFont") else {
        return std::ptr::null_mut();
    };
    unsafe { msg_send![class, systemFontOfSize: size, weight: weight] }
}

unsafe fn mono_digit_font(size: f64) -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSFont") else {
        return std::ptr::null_mut();
    };
    unsafe { msg_send![class, monospacedDigitSystemFontOfSize: size, weight: WEIGHT_REGULAR] }
}

/// A true fixed-pitch system font (SF Mono), for the process-monitor table
/// where every row's columns must line up.
unsafe fn monospace_font(size: f64) -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSFont") else {
        return std::ptr::null_mut();
    };
    unsafe { msg_send![class, monospacedSystemFontOfSize: size, weight: WEIGHT_REGULAR] }
}

/// A plain layer-backed `NSView`.
unsafe fn make_view(frame: NSRect) -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSView") else {
        return std::ptr::null_mut();
    };
    unsafe {
        let alloc: *mut AnyObject = msg_send![class, alloc];
        let view: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
        if !view.is_null() {
            let _: () = msg_send![view, setWantsLayer: true];
        }
        view
    }
}

/// Tint `view`'s layer: background color, corner radius.
unsafe fn tint_layer(view: *mut AnyObject, color: *mut AnyObject, radius: f64) {
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if layer.is_null() {
            return;
        }
        if !color.is_null() {
            let cg: *mut crate::macos_overlay::cg::CGColor = msg_send![color, CGColor];
            let _: () = msg_send![layer, setBackgroundColor: cg];
        }
        let _: () = msg_send![layer, setCornerRadius: radius];
    }
}

/// The blur card: an `NSVisualEffectView` with rounded corners, hairline
/// border, and the vibrant appearance matching the theme polarity, inside
/// a shadow-casting host view. Returns `(host, effect_view)`.
unsafe fn make_card(
    frame: NSRect,
    material: isize,
    colors: &OverlayColors,
    radius: f64,
) -> (*mut AnyObject, *mut AnyObject) {
    unsafe {
        let host = make_view(frame);
        if host.is_null() {
            return (host, std::ptr::null_mut());
        }
        // The host casts the shadow; the effect view clips to the rounded
        // shape, so the shadow must live one level up.
        let layer: *mut AnyObject = msg_send![host, layer];
        if !layer.is_null() {
            let shadow_color = ns_color([0.0, 0.0, 0.0, 1.0], 1.0);
            let cg: *mut crate::macos_overlay::cg::CGColor = msg_send![shadow_color, CGColor];
            let _: () = msg_send![layer, setShadowColor: cg];
            let _: () = msg_send![layer, setShadowOpacity: 0.42_f32];
            let _: () = msg_send![layer, setShadowRadius: 22.0_f64];
            let _: () = msg_send![layer, setShadowOffset: NSSize::new(0.0, -8.0)];
            let _: () = msg_send![layer, setMasksToBounds: false];
        }

        let Some(effect_class) = AnyClass::get(c"NSVisualEffectView") else {
            return (host, std::ptr::null_mut());
        };
        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
        let alloc: *mut AnyObject = msg_send![effect_class, alloc];
        let effect: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
        if effect.is_null() {
            return (host, effect);
        }
        let _: () = msg_send![effect, setMaterial: material];
        let _: () = msg_send![effect, setBlendingMode: BLENDING_WITHIN_WINDOW];
        let _: () = msg_send![effect, setState: STATE_ACTIVE];
        let _: () = msg_send![effect, setWantsLayer: true];
        let effect_layer: *mut AnyObject = msg_send![effect, layer];
        if !effect_layer.is_null() {
            let _: () = msg_send![effect_layer, setMasksToBounds: true];
            let _: () = msg_send![effect_layer, setBorderWidth: 1.0_f64];
        }
        // A translucent wash of the theme surface over the blur, pulling
        // the material toward the terminal theme. Structural (created once,
        // tinted by `update_card_colors` below and again on every reuse).
        let wash = make_view(bounds);
        if !wash.is_null() {
            let _: () = msg_send![wash, setAutoresizingMask: (1usize << 1) | (1usize << 4)];
            let _: () = msg_send![effect, addSubview: wash];
            release_owned(wash);
        }
        let _: () = msg_send![host, addSubview: effect];
        release_owned(effect);
        update_card_colors(effect, colors, radius);
        (host, effect)
    }
}

/// Refresh an existing card's theme-dependent styling in place: border
/// color, vibrant appearance, and the color wash's tint. Called both right
/// after [`make_card`] builds a fresh card and whenever [`card_for`] reuses
/// one, so a live theme-settings preview (which restyles the card on every
/// selection change) never needs to tear down the `NSVisualEffectView`.
unsafe fn update_card_colors(effect: *mut AnyObject, colors: &OverlayColors, radius: f64) {
    unsafe {
        let effect_layer: *mut AnyObject = msg_send![effect, layer];
        if !effect_layer.is_null() {
            let _: () = msg_send![effect_layer, setCornerRadius: radius];
            let border = ns_color(colors.border, 0.55);
            if !border.is_null() {
                let cg: *mut crate::macos_overlay::cg::CGColor = msg_send![border, CGColor];
                let _: () = msg_send![effect_layer, setBorderColor: cg];
            }
        }
        // Vibrant appearance following the theme's polarity, not the OS
        // setting, so a dark terminal theme keeps a dark card on a light
        // desktop (and vice versa).
        if let Some(appearance_class) = AnyClass::get(c"NSAppearance") {
            let name = NSString::from_str(if colors.is_dark() {
                "NSAppearanceNameVibrantDark"
            } else {
                "NSAppearanceNameVibrantLight"
            });
            let appearance: *mut AnyObject = msg_send![appearance_class, appearanceNamed: &*name];
            if !appearance.is_null() {
                let _: () = msg_send![effect, setAppearance: appearance];
            }
        }
        let wash = first_subview(effect);
        if !wash.is_null() {
            tint_layer(wash, ns_color(colors.surface_bg, 0.55), radius);
        }
    }
}

/// The persistent card mounted at `identifier`: if one is already in the
/// view tree, its frame and colors are refreshed in place and its content
/// (everything added to the returned `effect` view after the wash) is
/// stripped, keeping the `NSVisualEffectView` itself alive. Otherwise a
/// fresh card is built via [`make_modal_root`] + [`make_card`].
///
/// This is what makes content-only syncs (typing a query, moving the
/// selection, a live theme preview) cheap and flicker-free: only labels are
/// destroyed and recreated, never the blur view that caused a one-frame
/// vibrancy pop each time it was re-materialized. Callers add content
/// subviews to the returned `effect`; a null `root`/`effect` means
/// allocation failed and the caller should bail.
#[allow(clippy::too_many_arguments)]
unsafe fn card_for(
    view: *mut AnyObject,
    identifier: &str,
    pane: PaneRectPt,
    scrim: bool,
    card_frame: NSRect,
    material: isize,
    colors: &OverlayColors,
    radius: f64,
    modal_label: Option<&str>,
) -> (*mut AnyObject, *mut AnyObject) {
    unsafe {
        let root = find_subview(view, identifier);
        if !root.is_null() {
            let host = first_subview(root);
            let effect = first_subview(host);
            if !host.is_null() && !effect.is_null() {
                let _: () = msg_send![root, setFrame: frame_in_view(view, pane)];
                if scrim {
                    tint_layer(root, ns_color([0.0, 0.0, 0.0, 1.0], SCRIM_ALPHA), 0.0);
                }
                if let Some(label) = modal_label {
                    apply_modal_ax(root, label);
                }
                let _: () = msg_send![host, setFrame: card_frame];
                let bounds = NSRect::new(NSPoint::new(0.0, 0.0), card_frame.size);
                let _: () = msg_send![effect, setFrame: bounds];
                update_card_colors(effect, colors, radius);
                clear_content_subviews(effect);
                return (root, effect);
            }
            // Hierarchy doesn't match the `root -> host -> effect` shape we
            // build below (shouldn't happen) — discard and rebuild fresh.
            let _: () = msg_send![root, removeFromSuperview];
        }
        let root = make_modal_root(view, identifier, pane, scrim, modal_label);
        if root.is_null() {
            return (std::ptr::null_mut(), std::ptr::null_mut());
        }
        let (host, effect) = make_card(card_frame, material, colors, radius);
        if host.is_null() || effect.is_null() {
            return (root, std::ptr::null_mut());
        }
        let _: () = msg_send![root, addSubview: host];
        release_owned(host);
        (root, effect)
    }
}

/// A single-line, non-editable label.
unsafe fn make_label(
    text: &str,
    font: *mut AnyObject,
    color: *mut AnyObject,
    frame: NSRect,
) -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSTextField") else {
        return std::ptr::null_mut();
    };
    let string = NSString::from_str(text);
    unsafe {
        let label: *mut AnyObject = msg_send![class, labelWithString: &*string];
        if label.is_null() {
            return label;
        }
        if !font.is_null() {
            let _: () = msg_send![label, setFont: font];
        }
        if !color.is_null() {
            let _: () = msg_send![label, setTextColor: color];
        }
        let _: () = msg_send![label, setFrame: frame];
        let cell: *mut AnyObject = msg_send![label, cell];
        if !cell.is_null() {
            let _: () = msg_send![cell, setLineBreakMode: TRUNCATE_TAIL];
        }
        label
    }
}

/// A non-editable label that word-wraps onto at most `max_lines` lines in
/// `frame`, ending in "…" only if even that is not enough.
unsafe fn make_wrapping_label(
    text: &str,
    font: *mut AnyObject,
    color: *mut AnyObject,
    frame: NSRect,
    max_lines: isize,
) -> *mut AnyObject {
    unsafe {
        let label = make_label(text, font, color, frame);
        if label.is_null() {
            return label;
        }
        let _: () = msg_send![label, setMaximumNumberOfLines: max_lines];
        let cell: *mut AnyObject = msg_send![label, cell];
        if !cell.is_null() {
            let _: () = msg_send![cell, setLineBreakMode: WORD_WRAP];
            let _: () = msg_send![cell, setWraps: true];
            let _: () = msg_send![cell, setTruncatesLastVisibleLine: true];
        }
        label
    }
}

/// Height `text` takes in `font` word-wrapped at `width` points, as a
/// wrapping NSTextField lays it out (cell insets included).
unsafe fn wrapped_text_height(text: &str, font: *mut AnyObject, width: f64) -> f64 {
    let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, 10_000.0));
    unsafe {
        let label = make_wrapping_label(text, font, std::ptr::null_mut(), bounds, 0);
        if label.is_null() {
            return 0.0;
        }
        let cell: *mut AnyObject = msg_send![label, cell];
        if cell.is_null() {
            return 0.0;
        }
        let size: NSSize = msg_send![cell, cellSizeForBounds: bounds];
        size.height.ceil()
    }
}

pub(in crate::macos_overlay) fn palette_title_width(title: &str) -> f64 {
    let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(10_000.0, 17.0));
    unsafe {
        let font = system_font(PALETTE_TITLE_FONT, WEIGHT_REGULAR);
        let label = make_label(title, font, std::ptr::null_mut(), bounds);
        if label.is_null() {
            return f64::INFINITY;
        }
        let cell: *mut AnyObject = msg_send![label, cell];
        if cell.is_null() {
            return f64::INFINITY;
        }
        let size: NSSize = msg_send![cell, cellSize];
        size.width.ceil()
    }
}

/// Cut `label`'s text at its start instead of its end — for a value being
/// typed into, so the caret and the latest characters stay visible.
unsafe fn truncate_head(label: *mut AnyObject) {
    if label.is_null() {
        return;
    }
    unsafe {
        let cell: *mut AnyObject = msg_send![label, cell];
        if !cell.is_null() {
            let _: () = msg_send![cell, setLineBreakMode: TRUNCATE_HEAD];
        }
    }
}

/// The footer hints that fit `width` points in `font`: optional ones drop,
/// first to last, until the rest fit; the required ones (how to save, how
/// to leave) always stay. Returns the joined line and whether even the
/// required hints need a second line.
unsafe fn fit_footer_hints(
    hints: &[crate::theme_settings::FooterHintLine],
    width: f64,
    font: *mut AnyObject,
) -> (String, bool) {
    let join = |keep: &[bool]| {
        hints
            .iter()
            .zip(keep)
            .filter(|(_, keep)| **keep)
            .map(|(hint, _)| format!("{} {}", hint.key, hint.action))
            .collect::<Vec<_>>()
            .join("   ")
    };
    let mut keep = vec![true; hints.len()];
    let mut line = join(&keep);
    for (i, hint) in hints.iter().enumerate() {
        if unsafe { label_width(&line, font) } <= width {
            return (line, false);
        }
        if hint.optional {
            keep[i] = false;
            line = join(&keep);
        }
    }
    let overflow = unsafe { label_width(&line, font) } > width;
    (line, overflow)
}

/// Measured width of `text` in `font` as an NSTextField label (cell padding
/// included) — what a frame must be at least this wide to render without
/// tail truncation. Uses a throwaway autoreleased label + `sizeToFit`.
unsafe fn label_width(text: &str, font: *mut AnyObject) -> f64 {
    let Some(class) = AnyClass::get(c"NSTextField") else {
        return 0.0;
    };
    let string = NSString::from_str(text);
    unsafe {
        let label: *mut AnyObject = msg_send![class, labelWithString: &*string];
        if label.is_null() {
            return 0.0;
        }
        if !font.is_null() {
            let _: () = msg_send![label, setFont: font];
        }
        let _: () = msg_send![label, sizeToFit];
        let frame: NSRect = msg_send![label, frame];
        frame.size.width
    }
}

unsafe fn set_alignment(label: *mut AnyObject, alignment: isize) {
    if !label.is_null() {
        unsafe {
            let _: () = msg_send![label, setAlignment: alignment];
        }
    }
}

/// A label whose title carries per-character color/bold runs (the
/// palette's query-match highlight). `runs` maps char indices to
/// emphasized (accent + semibold) rendering.
///
/// Attribute keys are the ABI-stable literal values of
/// `NSFontAttributeName` (`@"NSFont"`) and `NSForegroundColorAttributeName`
/// (`@"NSColor"`), avoiding a link-time dependency on the constants.
unsafe fn make_match_label(
    text: &str,
    positions: &[usize],
    size: f64,
    base_color: *mut AnyObject,
    accent_color: *mut AnyObject,
    frame: NSRect,
) -> *mut AnyObject {
    unsafe {
        let label = make_label(text, system_font(size, WEIGHT_REGULAR), base_color, frame);
        if label.is_null() || positions.is_empty() {
            return label;
        }
        let Some(attr_class) = AnyClass::get(c"NSMutableAttributedString") else {
            return label;
        };
        let string = NSString::from_str(text);
        let alloc: *mut AnyObject = msg_send![attr_class, alloc];
        let attr: *mut AnyObject = msg_send![alloc, initWithString: &*string];
        if attr.is_null() {
            return label;
        }
        let font_key = NSString::from_str("NSFont");
        let color_key = NSString::from_str("NSColor");
        let base_font = system_font(size, WEIGHT_REGULAR);
        let bold_font = system_font(size, WEIGHT_SEMIBOLD);
        let full = NSRange {
            location: 0,
            length: text.encode_utf16().count(),
        };
        if !base_font.is_null() {
            let _: () = msg_send![attr, addAttribute: &*font_key, value: base_font, range: full];
        }
        if !base_color.is_null() {
            let _: () = msg_send![attr, addAttribute: &*color_key, value: base_color, range: full];
        }
        // Char indices → UTF-16 ranges (NSString indexing).
        let mut utf16_offsets = Vec::with_capacity(text.chars().count() + 1);
        let mut acc = 0usize;
        for ch in text.chars() {
            utf16_offsets.push(acc);
            acc += ch.len_utf16();
        }
        utf16_offsets.push(acc);
        for &pos in positions {
            let (Some(&start), Some(&end)) = (utf16_offsets.get(pos), utf16_offsets.get(pos + 1))
            else {
                continue;
            };
            let range = NSRange {
                location: start,
                length: end - start,
            };
            if !bold_font.is_null() {
                let _: () =
                    msg_send![attr, addAttribute: &*font_key, value: bold_font, range: range];
            }
            if !accent_color.is_null() {
                let _: () =
                    msg_send![attr, addAttribute: &*color_key, value: accent_color, range: range];
            }
        }
        let _: () = msg_send![label, setAttributedStringValue: attr];
        release_owned(attr);
        label
    }
}

/// A label built from multiple differently-colored text runs concatenated
/// together (R-33's sample line 2: `error`/`warning`/`info`/`ok` each in
/// their own ANSI color) — the same `NSMutableAttributedString` per-range
/// coloring [`make_match_label`] uses for fuzzy-highlight runs, generalized
/// to caller-supplied spans instead of a fixed base/accent pair.
unsafe fn make_spans_label(
    spans: &[(&str, *mut AnyObject)],
    font: *mut AnyObject,
    frame: NSRect,
) -> *mut AnyObject {
    unsafe {
        let text: String = spans.iter().map(|(t, _)| *t).collect();
        let label = make_label(&text, font, std::ptr::null_mut(), frame);
        if label.is_null() {
            return label;
        }
        let Some(attr_class) = AnyClass::get(c"NSMutableAttributedString") else {
            return label;
        };
        let string = NSString::from_str(&text);
        let alloc: *mut AnyObject = msg_send![attr_class, alloc];
        let attr: *mut AnyObject = msg_send![alloc, initWithString: &*string];
        if attr.is_null() {
            return label;
        }
        let font_key = NSString::from_str("NSFont");
        let color_key = NSString::from_str("NSColor");
        let full = NSRange {
            location: 0,
            length: text.encode_utf16().count(),
        };
        if !font.is_null() {
            let _: () = msg_send![attr, addAttribute: &*font_key, value: font, range: full];
        }
        let mut offset = 0usize;
        for (span_text, color) in spans {
            let len = span_text.encode_utf16().count();
            let range = NSRange {
                location: offset,
                length: len,
            };
            if !color.is_null() {
                let _: () = msg_send![attr, addAttribute: &*color_key, value: *color, range: range];
            }
            offset += len;
        }
        let _: () = msg_send![label, setAttributedStringValue: attr];
        release_owned(attr);
        label
    }
}

/// The full-pane modal root: scrim + identifier + optional `AXDialog`
/// semantics, added to the content view. Children are laid out in the root's
/// unflipped coordinates via [`from_top`].
unsafe fn make_modal_root(
    view: *mut AnyObject,
    identifier: &str,
    pane: PaneRectPt,
    scrim: bool,
    modal_label: Option<&str>,
) -> *mut AnyObject {
    unsafe {
        let frame = frame_in_view(view, pane);
        let root = make_view(frame);
        if root.is_null() {
            return root;
        }
        let ident = NSString::from_str(identifier);
        let _: () = msg_send![root, setIdentifier: &*ident];
        if scrim {
            tint_layer(root, ns_color([0.0, 0.0, 0.0, 1.0], SCRIM_ALPHA), 0.0);
        }
        if let Some(label) = modal_label {
            apply_modal_ax(root, label);
        }
        let _: () = msg_send![view, addSubview: root];
        release_owned(root);
        root
    }
}

// -----------------------------------------------------------------------
// command palette
// -----------------------------------------------------------------------

pub(in crate::macos_overlay) fn rebuild_palette(
    window: &Window,
    model: Option<(&CommandPaletteSnapshot, PaneRectPt)>,
    colors: &OverlayColors,
    ax: &ModalAxActions,
) {
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        let Some((snap, pane)) = model else {
            remove_modal_subview(view, ID_PALETTE, ax);
            return;
        };

        let PaletteCardLayout {
            card_w,
            card_h,
            card_x,
            card_top,
            offset,
            shown,
        } = PaletteCardLayout::new(pane, snap);
        let visible = &snap.rows[offset..offset + shown];
        let empty = snap.rows.is_empty();
        let card_frame = NSRect::new(
            NSPoint::new(card_x, from_top(pane.h, card_top, card_h)),
            NSSize::new(card_w, card_h),
        );
        let (root, effect) = card_for(
            view,
            ID_PALETTE,
            pane,
            true,
            card_frame,
            MATERIAL_POPOVER,
            colors,
            CARD_RADIUS,
            Some("Command Palette"),
        );
        if root.is_null() || effect.is_null() {
            return;
        }

        let fg = ns_color(colors.surface_fg, 1.0);
        let muted = ns_color(colors.muted, 1.0);
        let accent = ns_color(colors.accent, 1.0);

        // Query row: accent prompt, query text (or placeholder), accent
        // caret, right-aligned counter.
        let prompt = make_label(
            "\u{276f}",
            system_font(15.0, WEIGHT_SEMIBOLD),
            accent,
            NSRect::new(
                NSPoint::new(CARD_PAD_H, from_top(card_h, 13.0, 20.0)),
                NSSize::new(18.0, 20.0),
            ),
        );
        if !prompt.is_null() {
            let _: () = msg_send![effect, addSubview: prompt];
        }
        let shown_entries = visible
            .iter()
            .filter(|row| matches!(row, PaletteRow::Entry { .. }))
            .count();
        let counter = (shown_entries < snap.total_entries)
            .then(|| format!("{shown_entries}/{}", snap.total_entries));
        let counter_w = if counter.is_some() { 64.0 } else { 0.0 };
        let query_x = CARD_PAD_H + 22.0;
        let query_frame = NSRect::new(
            NSPoint::new(query_x, from_top(card_h, 13.0, 20.0)),
            NSSize::new(card_w - query_x - CARD_PAD_H - counter_w, 20.0),
        );
        let query_label = if snap.query.is_empty() {
            make_label(
                "Type a command\u{2026}",
                system_font(15.0, WEIGHT_REGULAR),
                muted,
                query_frame,
            )
        } else {
            // The accent caret rides in the attributed string, at the
            // field's caret (the query is edited in place, not only appended).
            let caret_pos = snap
                .query_caret
                .unwrap_or(usize::MAX)
                .min(snap.query.chars().count());
            let mut text: String = snap.query.chars().take(caret_pos).collect();
            text.push('\u{258f}');
            text.extend(snap.query.chars().skip(caret_pos));
            make_match_label(&text, &[caret_pos], 15.0, fg, accent, query_frame)
        };
        if !query_label.is_null() {
            apply_text_field_ax(
                query_label,
                "Command Palette",
                &snap.query,
                Some("Type a command\u{2026}"),
            );
            let _: () = msg_send![effect, addSubview: query_label];
        }
        if let Some(counter) = counter {
            let label = make_label(
                &counter,
                mono_digit_font(11.0),
                muted,
                NSRect::new(
                    NSPoint::new(
                        card_w - CARD_PAD_H - counter_w,
                        from_top(card_h, 16.0, 14.0),
                    ),
                    NSSize::new(counter_w, 14.0),
                ),
            );
            if !label.is_null() {
                set_alignment(label, ALIGN_RIGHT);
                let _: () = msg_send![effect, addSubview: label];
            }
        }
        // Hairline rule under the query row.
        let rule = make_view(NSRect::new(
            NSPoint::new(0.0, from_top(card_h, QUERY_ROW_H, 1.0)),
            NSSize::new(card_w, 1.0),
        ));
        if !rule.is_null() {
            tint_layer(rule, ns_color(colors.border, 0.5), 0.0);
            let _: () = msg_send![effect, addSubview: rule];
            release_owned(rule);
        }

        if empty {
            let label = make_label(
                "No matching commands. Backspace to edit, Esc to close.",
                system_font(13.0, WEIGHT_REGULAR),
                muted,
                NSRect::new(
                    NSPoint::new(CARD_PAD_H, from_top(card_h, QUERY_ROW_H + 10.0, 18.0)),
                    NSSize::new(card_w - CARD_PAD_H * 2.0, 18.0),
                ),
            );
            if !label.is_null() {
                set_alignment(label, ALIGN_CENTER);
                let _: () = msg_send![effect, addSubview: label];
            }
        } else {
            let mut y_top = QUERY_ROW_H + 1.0 + LIST_PAD_V;
            for (i, row) in visible.iter().enumerate() {
                match row {
                    PaletteRow::Header { label } => {
                        let header = make_label(
                            &label.to_uppercase(),
                            system_font(10.5, WEIGHT_SEMIBOLD),
                            muted,
                            NSRect::new(
                                NSPoint::new(
                                    CARD_PAD_H,
                                    from_top(card_h, y_top + HEADER_ROW_H - 16.0, 13.0),
                                ),
                                NSSize::new(card_w - CARD_PAD_H * 2.0, 13.0),
                            ),
                        );
                        if !header.is_null() {
                            let _: () = msg_send![effect, addSubview: header];
                        }
                        y_top += HEADER_ROW_H;
                    }
                    PaletteRow::Entry {
                        title,
                        hint,
                        match_positions,
                        enabled,
                    } => {
                        let selected = offset + i == snap.selected;
                        let row_w = card_w - 16.0;
                        let row_view = make_ax_row(
                            NSRect::new(
                                NSPoint::new(8.0, from_top(card_h, y_top, ENTRY_ROW_H)),
                                NSSize::new(row_w, ENTRY_ROW_H),
                            ),
                            &format_ax_item(title, hint.as_deref()),
                            selected,
                        );
                        if selected && !row_view.is_null() {
                            tint_layer(row_view, ns_color(colors.selected_bg, 1.0), 6.0);
                        }
                        let hint_w = if hint.is_some() { 110.0 } else { 0.0 };
                        let title_frame = NSRect::new(
                            NSPoint::new(CARD_PAD_H - 8.0, from_top(ENTRY_ROW_H, 5.0, 17.0)),
                            NSSize::new(card_w - CARD_PAD_H * 2.0 - hint_w, 17.0),
                        );
                        let title_fg = if *enabled { fg } else { muted };
                        let match_accent = if *enabled { accent } else { muted };
                        let title_label = make_match_label(
                            title,
                            match_positions,
                            PALETTE_TITLE_FONT,
                            title_fg,
                            match_accent,
                            title_frame,
                        );
                        let container = if row_view.is_null() { effect } else { row_view };
                        if !title_label.is_null() {
                            let _: () = msg_send![container, addSubview: title_label];
                        }
                        if let Some(hint) = hint {
                            let label = make_label(
                                hint,
                                system_font(12.0, WEIGHT_REGULAR),
                                muted,
                                NSRect::new(
                                    NSPoint::new(
                                        row_w - (CARD_PAD_H - 8.0) - hint_w,
                                        from_top(ENTRY_ROW_H, 6.0, 15.0),
                                    ),
                                    NSSize::new(hint_w, 15.0),
                                ),
                            );
                            if !label.is_null() {
                                set_alignment(label, ALIGN_RIGHT);
                                let _: () = msg_send![container, addSubview: label];
                            }
                        }
                        if !row_view.is_null() {
                            let _: () = msg_send![effect, addSubview: row_view];
                            release_owned(row_view);
                        }
                        y_top += ENTRY_ROW_H;
                    }
                }
            }
        }
        // Key legend under the list (PAL-7), naming only keys that act now.
        let footer_rule = make_view(NSRect::new(
            NSPoint::new(0.0, from_top(card_h, card_h - PALETTE_FOOTER_H, 1.0)),
            NSSize::new(card_w, 1.0),
        ));
        if !footer_rule.is_null() {
            tint_layer(footer_rule, ns_color(colors.border, 0.5), 0.0);
            let _: () = msg_send![effect, addSubview: footer_rule];
            release_owned(footer_rule);
        }
        let legend = make_label(
            &noa_render::command_palette_legend(snap, usize::MAX),
            system_font(11.5, WEIGHT_REGULAR),
            muted,
            NSRect::new(
                NSPoint::new(
                    CARD_PAD_H,
                    from_top(card_h, card_h - PALETTE_FOOTER_H + 6.0, 15.0),
                ),
                NSSize::new(card_w - CARD_PAD_H * 2.0, 15.0),
            ),
        );
        if !legend.is_null() {
            let _: () = msg_send![effect, addSubview: legend];
        }
        apply_modal_ax_actions(view, root, ax);
    }
}

// -----------------------------------------------------------------------
// theme settings
// -----------------------------------------------------------------------

pub(in crate::macos_overlay) fn rebuild_theme_settings(
    window: &Window,
    model: Option<(ThemeSettingsViewModel, PaneRectPt)>,
    colors: &OverlayColors,
    ax: &ModalAxActions,
) {
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        let Some((vm, pane)) = model else {
            remove_modal_subview(view, ID_THEME, ax);
            return;
        };

        // `pane` is the window's whole pane area (beside the sidebar), not
        // the focused split, so a narrow split never squeezes the card
        // (SET-1).
        let card_w = theme_settings_card_w(pane.w);
        let narrow = card_w < THEME_SETTINGS_NARROW_W;
        // The card height is content-driven: title block + exactly one
        // section (the theme list+sample pane in Theme mode, the settings
        // rows in Settings mode — a session never shows both, DEC-2) +
        // footer. When the pane is short, shrink that one section's row
        // count around the selection (min 3 rows) — the same degradation
        // policy the combined card used, so every row stays reachable.
        let pad = 20.0;
        // R-29/R-30 (ux.md §5): +20pt over the pre-v2 86.0 for the new
        // favorites/attribute chip row — native grows the card height for
        // it (FM-06's native degrade strategy) instead of shrinking the
        // list, the opposite of the wgpu fixed-grid path's choice (§5 Open
        // Question, resolved differently per path since one has a dynamic
        // card height and the other doesn't). Settings mode is unaffected
        // — it uses its own independent `settings_top`, not this constant.
        let list_top = THEME_LIST_TOP;
        let chip_row_y = 84.0;
        let row_h = THEME_ROW_H;
        let srow_h = SETTINGS_ROW_H;
        let footer_h = SETTINGS_FOOTER_H;
        let settings_total = vm.settings_items.len();
        // Settings mode has no filter line/theme list above it, so its
        // search hint sits where the "Theme"/"Sample" column headers
        // otherwise would (y=46); rows start directly below the hint.
        let settings_top = SETTINGS_TOP;
        // R-6 fixed line (Addendum D-3/FM-04): always reserve the
        // description line.
        let description_h = SETTINGS_DESCRIPTION_H;
        let search_h = SETTINGS_SEARCH_H;
        let ThemeSettingsLayout {
            list_rows,
            settings_rows,
            card_h,
        } = ThemeSettingsLayout::new(
            pane.h,
            vm.mode,
            vm.themes.len(),
            settings_total,
            vm.error.is_some(),
        );
        let card_frame = NSRect::new(
            NSPoint::new(
                (pane.w - card_w) / 2.0,
                from_top(pane.h, (pane.h - card_h) / 2.0, card_h),
            ),
            NSSize::new(card_w, card_h),
        );
        let title_text = match vm.mode {
            ThemeSettingsMode::Theme => "Theme",
            ThemeSettingsMode::Settings => "Settings",
        };
        let (root, effect) = card_for(
            view,
            ID_THEME,
            pane,
            true,
            card_frame,
            MATERIAL_POPOVER,
            colors,
            CARD_RADIUS,
            Some(title_text),
        );
        if root.is_null() || effect.is_null() {
            return;
        }

        let fg = ns_color(colors.surface_fg, 1.0);
        let muted = ns_color(colors.muted, 1.0);
        let accent = ns_color(colors.accent, 1.0);
        let danger = ns_color(colors.danger, 1.0);

        // Title row + save badge.
        let title = make_label(
            title_text,
            system_font(15.0, WEIGHT_SEMIBOLD),
            fg,
            NSRect::new(
                NSPoint::new(pad, from_top(card_h, 16.0, 20.0)),
                NSSize::new(240.0, 20.0),
            ),
        );
        if !title.is_null() {
            let _: () = msg_send![effect, addSubview: title];
        }
        // Right of the title: the unsaved-edit count (SET-2), then — when
        // it still fits — the "updates on Save" note. The count wins the
        // room: it is what Esc would throw away.
        let note_font = system_font(11.0, WEIGHT_MEDIUM);
        let title_end = pad + label_width(title_text, system_font(15.0, WEIGHT_SEMIBOLD)) + 12.0;
        let mut right = card_w - pad;
        if let Some(unsaved) = &vm.unsaved {
            let w = label_width(unsaved, note_font)
                .min(right - title_end)
                .max(0.0);
            let label = make_label(
                unsaved,
                note_font,
                fg,
                NSRect::new(
                    NSPoint::new(right - w, from_top(card_h, 19.0, 14.0)),
                    NSSize::new(w, 14.0),
                ),
            );
            if !label.is_null() {
                set_alignment(label, ALIGN_RIGHT);
                let _: () = msg_send![effect, addSubview: label];
            }
            right -= w + 12.0;
        }
        if let Some(badge) = vm.badge {
            let w = label_width(badge, note_font);
            if right - w >= title_end {
                let label = make_label(
                    badge,
                    note_font,
                    accent,
                    NSRect::new(
                        NSPoint::new(right - w, from_top(card_h, 19.0, 14.0)),
                        NSSize::new(w, 14.0),
                    ),
                );
                if !label.is_null() {
                    set_alignment(label, ALIGN_RIGHT);
                    let _: () = msg_send![effect, addSubview: label];
                }
            }
        }

        let section_label = |text: &str, focused: bool, x: f64, y_top: f64, w: f64| {
            let color = if focused { accent } else { muted };
            let label = make_label(
                &text.to_uppercase(),
                system_font(10.5, WEIGHT_SEMIBOLD),
                color,
                NSRect::new(
                    NSPoint::new(x, from_top(card_h, y_top, 13.0)),
                    NSSize::new(w, 13.0),
                ),
            );
            if !label.is_null() {
                let _: () = msg_send![effect, addSubview: label];
            }
        };

        match vm.mode {
            ThemeSettingsMode::Theme => {
                // Left column: theme list. Right column: sample swatches —
                // dropped on a narrow card, where the list takes the whole
                // width (the terminal behind still previews the theme).
                let col_split = if narrow { card_w - 8.0 } else { card_w * 0.46 };
                section_label(
                    if vm.theme_section_focused {
                        "Theme \u{25cf}"
                    } else {
                        "Theme"
                    },
                    vm.theme_section_focused,
                    pad,
                    46.0,
                    col_split - pad,
                );
                if !narrow {
                    section_label("Sample", false, col_split + 12.0, 46.0, 120.0);
                }

                // Filter line (left) + R-26 live match count (right).
                let count_w = 70.0;
                let filter = make_label(
                    &format!("/{}", vm.filter),
                    mono_digit_font(12.0),
                    muted,
                    NSRect::new(
                        NSPoint::new(pad, from_top(card_h, THEME_FILTER_TOP, SETTINGS_SEARCH_H)),
                        NSSize::new(col_split - pad - 8.0 - count_w, 16.0),
                    ),
                );
                if !filter.is_null() {
                    apply_text_field_ax(filter, "Filter themes", &vm.filter, None);
                    let _: () = msg_send![effect, addSubview: filter];
                }
                let match_count = make_label(
                    &vm.match_count,
                    mono_digit_font(12.0),
                    muted,
                    NSRect::new(
                        NSPoint::new(col_split - pad - count_w, from_top(card_h, 64.0, 16.0)),
                        NSSize::new(count_w, 16.0),
                    ),
                );
                if !match_count.is_null() {
                    set_alignment(match_count, ALIGN_RIGHT);
                    let _: () = msg_send![effect, addSubview: match_count];
                }

                // R-29/R-30 (ux.md §5): attribute segments + local `⌃D
                // cycle` hint on the left, the favorites chip (its own
                // local `⌃⇧F` hint already baked into the label, A-1)
                // right-aligned near the column boundary.
                // Everything on this row is sized from measured text, not
                // fixed slots — the left column (col_split - pad wide, ~284pt
                // at the full 660pt card) has no room to spare: measured, the
                // three segments + `⌃D cycle` + the full favorites chip come
                // within ~10pt of filling it, so a fixed-width layout either
                // overlaps or ellipsizes ("☆ F…").
                let seg_font = system_font(11.5, WEIGHT_REGULAR);
                let hint_font = system_font(10.5, WEIGHT_REGULAR);
                let mut seg_x = pad;
                for segment in vm.attribute_segments.iter() {
                    let text_w = label_width(segment.label, seg_font);
                    let seg_w = text_w + 12.0;
                    if segment.active {
                        let bg = make_view(NSRect::new(
                            NSPoint::new(seg_x, from_top(card_h, chip_row_y, 20.0)),
                            NSSize::new(seg_w, 20.0),
                        ));
                        if !bg.is_null() {
                            tint_layer(bg, ns_color(colors.selected_bg, 1.0), 6.0);
                            let _: () = msg_send![effect, addSubview: bg];
                            release_owned(bg);
                        }
                    }
                    let label = make_label(
                        segment.label,
                        seg_font,
                        if segment.active { accent } else { muted },
                        NSRect::new(
                            NSPoint::new(seg_x + 6.0, from_top(card_h, chip_row_y + 3.0, 14.0)),
                            NSSize::new(text_w, 14.0),
                        ),
                    );
                    if !label.is_null() {
                        let _: () = msg_send![effect, addSubview: label];
                    }
                    seg_x += seg_w;
                }
                let hint_w = label_width(vm.attribute_hint, hint_font);
                let attr_hint = make_label(
                    vm.attribute_hint,
                    hint_font,
                    muted,
                    NSRect::new(
                        NSPoint::new(seg_x + 6.0, from_top(card_h, chip_row_y + 3.0, 14.0)),
                        NSSize::new(hint_w, 14.0),
                    ),
                );
                if !attr_hint.is_null() {
                    let _: () = msg_send![effect, addSubview: attr_hint];
                }
                // The favorites chip right-aligns to just short of the sample
                // column (the SAMPLE header sits at col_split + 12, so
                // col_split - 8 still leaves a 20pt gutter), and must never
                // reach back into the `⌃D cycle` hint. It renders at the
                // hint's 10.5pt — the full "☆ Favorites ⌃⇧F" doesn't fit the
                // remaining span at 11.5pt — and when even that can't fit
                // (narrow card), drops its "⌃⇧F" suffix rather than
                // ellipsizing mid-word.
                let hint_end = seg_x + 6.0 + hint_w;
                let chip_right = col_split - 8.0;
                let chip_min_x = hint_end + 8.0;
                let full_w = label_width(vm.favorites_chip, hint_font);
                let chip_text = if chip_right - full_w >= chip_min_x {
                    vm.favorites_chip
                } else {
                    vm.favorites_chip
                        .trim_end_matches("\u{2303}\u{21e7}F")
                        .trim_end()
                };
                let favorites_x = (chip_right - label_width(chip_text, hint_font)).max(chip_min_x);
                let favorites_w = (chip_right - favorites_x).max(0.0);
                let favorites = make_label(
                    chip_text,
                    hint_font,
                    if vm.favorites_only { accent } else { muted },
                    NSRect::new(
                        NSPoint::new(favorites_x, from_top(card_h, chip_row_y + 3.0, 14.0)),
                        NSSize::new(favorites_w, 14.0),
                    ),
                );
                if !favorites.is_null() {
                    set_alignment(favorites, ALIGN_RIGHT);
                    let _: () = msg_send![effect, addSubview: favorites];
                }

                // Theme list rows, re-windowed around the highlight when the
                // short-card policy shrank the list below the VM's window.
                let theme_highlight = vm
                    .themes
                    .iter()
                    .position(|row| row.highlighted)
                    .unwrap_or(0);
                let (theme_off, theme_shown) =
                    overlay_scroll_window(vm.themes.len(), theme_highlight, list_rows);
                let tag_font = system_font(11.0, WEIGHT_REGULAR);
                let current_w = label_width(CURRENT_THEME_NOTE, tag_font);
                for (i, theme_row) in vm.themes[theme_off..theme_off + theme_shown]
                    .iter()
                    .enumerate()
                {
                    let (name, highlighted, favorite) =
                        (&theme_row.name, &theme_row.highlighted, &theme_row.favorite);
                    let y_top = list_top + i as f64 * row_h;
                    let row_x = pad - 8.0;
                    let row_view = make_ax_row(
                        NSRect::new(
                            NSPoint::new(row_x, from_top(card_h, y_top, row_h)),
                            NSSize::new(col_split - pad, row_h),
                        ),
                        &theme_row_ax_label(name, *favorite, theme_row.current),
                        *highlighted,
                    );
                    if *highlighted && !row_view.is_null() {
                        tint_layer(row_view, ns_color(colors.selected_bg, 1.0), 6.0);
                    }
                    // R-29 (§4): a star only on favorited rows, at the row's
                    // right end — the name label's width shrinks to leave
                    // room, never overlapping the fuzzy-highlighted text at
                    // its left.
                    let star_w = if *favorite { 16.0 } else { 0.0 };
                    // SET-10: the theme Esc returns to says so, left of
                    // the star, while the list browses others.
                    let tag_w = if theme_row.current {
                        current_w + 6.0
                    } else {
                        0.0
                    };
                    let label = make_label(
                        name,
                        system_font(
                            13.0,
                            if *highlighted {
                                WEIGHT_MEDIUM
                            } else {
                                WEIGHT_REGULAR
                            },
                        ),
                        if *highlighted && vm.theme_section_focused {
                            accent
                        } else {
                            fg
                        },
                        NSRect::new(
                            NSPoint::new(pad - row_x, from_top(row_h, 4.0, 17.0)),
                            NSSize::new(col_split - pad - 12.0 - star_w - tag_w, 17.0),
                        ),
                    );
                    let container = if row_view.is_null() { effect } else { row_view };
                    if !label.is_null() {
                        let _: () = msg_send![container, addSubview: label];
                    }
                    if theme_row.current {
                        let tag = make_label(
                            CURRENT_THEME_NOTE,
                            tag_font,
                            muted,
                            NSRect::new(
                                NSPoint::new(
                                    col_split - pad - star_w - tag_w - row_x,
                                    from_top(row_h, 5.0, 15.0),
                                ),
                                NSSize::new(current_w, 15.0),
                            ),
                        );
                        if !tag.is_null() {
                            let _: () = msg_send![container, addSubview: tag];
                        }
                    }
                    if *favorite {
                        let star = make_label(
                            "\u{2605}",
                            system_font(12.0, WEIGHT_REGULAR),
                            accent,
                            NSRect::new(
                                NSPoint::new(
                                    col_split - pad - star_w - row_x,
                                    from_top(row_h, 4.0, 17.0),
                                ),
                                NSSize::new(star_w, 17.0),
                            ),
                        );
                        if !star.is_null() {
                            let _: () = msg_send![container, addSubview: star];
                        }
                    }
                    if !row_view.is_null() {
                        let _: () = msg_send![effect, addSubview: row_view];
                        release_owned(row_view);
                    }
                }

                // Sample swatches: ANSI 8x2 grid, semantic row, truecolor
                // ramp. On short cards the list shrinks first; drop any
                // swatch row that would cross past its bottom.
                let sw = 18.0;
                let gap = 4.0;
                let sample_x = col_split + 12.0;
                let swatch_limit = if narrow {
                    0.0
                } else {
                    list_top + list_rows as f64 * row_h
                };
                for (i, &(r, g, b)) in vm.ansi_swatches.iter().enumerate() {
                    let row = i / 8;
                    let col = i % 8;
                    let y_top = list_top + row as f64 * (sw + gap);
                    if y_top + sw > swatch_limit {
                        continue;
                    }
                    let square = make_view(NSRect::new(
                        NSPoint::new(
                            sample_x + col as f64 * (sw + gap),
                            from_top(card_h, y_top, sw),
                        ),
                        NSSize::new(sw, sw),
                    ));
                    if !square.is_null() {
                        let color = [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0];
                        tint_layer(square, ns_color(color, 1.0), 4.0);
                        let _: () = msg_send![effect, addSubview: square];
                        release_owned(square);
                    }
                }
                let semantic_top = list_top + 2.0 * (sw + gap) + 4.0;
                for (i, &(r, g, b)) in vm.semantic_swatches.iter().enumerate() {
                    if semantic_top + sw > swatch_limit {
                        break;
                    }
                    let w = 2.0 * sw + gap;
                    let square = make_view(NSRect::new(
                        NSPoint::new(
                            sample_x + i as f64 * (w + gap),
                            from_top(card_h, semantic_top, sw),
                        ),
                        NSSize::new(w, sw),
                    ));
                    if !square.is_null() {
                        let color = [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0];
                        tint_layer(square, ns_color(color, 1.0), 4.0);
                        let _: () = msg_send![effect, addSubview: square];
                        release_owned(square);
                    }
                }
                let mut ramp_bottom = semantic_top + sw;
                if vm.show_truecolor_ramp && semantic_top + sw + gap + 4.0 + 10.0 <= swatch_limit {
                    let ramp_top = semantic_top + sw + gap + 4.0;
                    let ramp_w = 8.0 * (sw + gap) - gap;
                    let steps = 16;
                    let step_w = ramp_w / steps as f64;
                    for step in 0..steps {
                        let t = step as f32 / (steps - 1) as f32;
                        let span = (0xe0 - 0x20) as f32 / 255.0;
                        let r = 0x20 as f32 / 255.0 + t * span;
                        let b = 0xe0 as f32 / 255.0 - t * span;
                        let square = make_view(NSRect::new(
                            NSPoint::new(
                                sample_x + step as f64 * step_w,
                                from_top(card_h, ramp_top, 10.0),
                            ),
                            NSSize::new(step_w + 0.5, 10.0),
                        ));
                        if !square.is_null() {
                            tint_layer(
                                square,
                                ns_color([r, 0x60 as f32 / 255.0, b, 1.0], 1.0),
                                0.0,
                            );
                            let _: () = msg_send![effect, addSubview: square];
                            release_owned(square);
                        }
                    }
                    ramp_bottom = ramp_top + 10.0;
                }

                // R-33: representative sample text lines, below the
                // truecolor ramp (ux.md §7's "color chip → text-in-context"
                // ordering); R-27's contrast readout goes last (ux.md §3's
                // "abstract → concrete → summary number" ordering).
                let sample_line_h = 15.0;
                let mut y = ramp_bottom + 8.0;
                for line in &vm.sample_lines {
                    if y + sample_line_h > swatch_limit {
                        break;
                    }
                    let bg = make_view(NSRect::new(
                        NSPoint::new(sample_x, from_top(card_h, y, sample_line_h)),
                        NSSize::new(8.0 * (sw + gap) - gap, sample_line_h),
                    ));
                    if !bg.is_null() {
                        let (br, bgc, bb) = line.bg;
                        tint_layer(
                            bg,
                            ns_color(
                                [
                                    br as f32 / 255.0,
                                    bgc as f32 / 255.0,
                                    bb as f32 / 255.0,
                                    1.0,
                                ],
                                1.0,
                            ),
                            3.0,
                        );
                        let _: () = msg_send![effect, addSubview: bg];
                        release_owned(bg);
                    }
                    let spans: Vec<(&str, *mut AnyObject)> = line
                        .spans
                        .iter()
                        .map(|(text, (r, g, b))| {
                            (
                                text.as_str(),
                                ns_color(
                                    [*r as f32 / 255.0, *g as f32 / 255.0, *b as f32 / 255.0, 1.0],
                                    1.0,
                                ),
                            )
                        })
                        .collect();
                    let label = make_spans_label(
                        &spans,
                        system_font(11.0, WEIGHT_REGULAR),
                        NSRect::new(
                            NSPoint::new(sample_x + 4.0, from_top(card_h, y + 1.0, 13.0)),
                            NSSize::new(8.0 * (sw + gap) - gap - 8.0, 13.0),
                        ),
                    );
                    if !label.is_null() {
                        let _: () = msg_send![effect, addSubview: label];
                    }
                    y += sample_line_h + 3.0;
                }
                if let Some((contrast_text, warn)) = &vm.contrast
                    && y + sample_line_h <= swatch_limit
                {
                    let contrast_label_view = make_label(
                        contrast_text,
                        system_font(11.0, WEIGHT_REGULAR),
                        if *warn { danger } else { muted },
                        NSRect::new(
                            NSPoint::new(sample_x, from_top(card_h, y + 1.0, 13.0)),
                            NSSize::new(8.0 * (sw + gap) - gap, 13.0),
                        ),
                    );
                    if !contrast_label_view.is_null() {
                        let _: () = msg_send![effect, addSubview: contrast_label_view];
                    }
                }
            }
            ThemeSettingsMode::Settings => {
                // Full-width rows, windowed around the selection when the
                // short-card policy cut the visible count down.
                let search_text = if vm.search_active {
                    format!("/{}", vm.search_query)
                } else {
                    "/ Press Tab to search settings".to_string()
                };
                let search_line = make_label(
                    &search_text,
                    mono_digit_font(12.0),
                    muted,
                    NSRect::new(
                        NSPoint::new(pad, from_top(card_h, SETTINGS_SEARCH_TOP, search_h)),
                        NSSize::new(card_w - pad * 2.0, search_h),
                    ),
                );
                if !search_line.is_null() {
                    if vm.search_active {
                        apply_text_field_ax(search_line, "Search settings", &vm.search_query, None);
                    }
                    let _: () = msg_send![effect, addSubview: search_line];
                }
                let rows_top = settings_top;
                if vm.search_active && vm.settings_visible.is_empty() {
                    let empty = make_label(
                        &format!(
                            "No settings match \u{201c}{}\u{201d} \u{b7} {} opens Theme",
                            vm.search_query,
                            crate::theme_settings::FOOTER_KEY_BACKTAB,
                        ),
                        system_font(12.5, WEIGHT_REGULAR),
                        muted,
                        NSRect::new(
                            NSPoint::new(pad, from_top(card_h, rows_top + 8.0, 16.0)),
                            NSSize::new(card_w - pad * 2.0, 16.0),
                        ),
                    );
                    if !empty.is_null() {
                        set_alignment(empty, ALIGN_CENTER);
                        let _: () = msg_send![effect, addSubview: empty];
                    }
                } else {
                    let highlight = vm
                        .settings_items
                        .iter()
                        .position(|item| {
                            matches!(item, SettingsListItem::Row(idx) if vm.rows[*idx].selected)
                        })
                        .unwrap_or(0);
                    let window = settings_list_window(settings_total, highlight, settings_rows);
                    let cue_w = SETTINGS_CUE_W;
                    let columns = settings_columns(card_w);
                    for (i, item) in vm.settings_items[window.offset..window.offset + window.shown]
                        .iter()
                        .enumerate()
                    {
                        let y_top = rows_top + i as f64 * srow_h;
                        let cue = if i == 0 && window.more_above {
                            Some("\u{2191}")
                        } else if i + 1 == window.shown && window.more_below {
                            Some("\u{2193}")
                        } else {
                            None
                        };
                        if let Some(cue) = cue {
                            let label = make_label(
                                cue,
                                system_font(12.0, WEIGHT_REGULAR),
                                muted,
                                NSRect::new(
                                    NSPoint::new(
                                        card_w - pad - cue_w + 4.0,
                                        from_top(card_h, y_top + 4.0, 16.0),
                                    ),
                                    NSSize::new(cue_w, 16.0),
                                ),
                            );
                            if !label.is_null() {
                                set_alignment(label, ALIGN_RIGHT);
                                let _: () = msg_send![effect, addSubview: label];
                            }
                        }
                        let row_idx = match *item {
                            SettingsListItem::Heading(section) => {
                                let heading = make_label(
                                    &section.label().to_uppercase(),
                                    system_font(10.5, WEIGHT_SEMIBOLD),
                                    muted,
                                    NSRect::new(
                                        NSPoint::new(
                                            pad,
                                            from_top(card_h, y_top + srow_h - 16.0, 13.0),
                                        ),
                                        NSSize::new(card_w - pad * 2.0 - cue_w, 13.0),
                                    ),
                                );
                                if !heading.is_null() {
                                    let _: () = msg_send![effect, addSubview: heading];
                                }
                                continue;
                            }
                            SettingsListItem::Row(row_idx) => row_idx,
                        };
                        let row = &vm.rows[row_idx];
                        // C-5: while flashing, every text color below is
                        // forced to `fg` — the row's background becomes
                        // `colors.accent`, and neither the badge's normal
                        // `accent` color nor the label/value's normal
                        // `accent`/`muted` choices are guaranteed to
                        // contrast against an accent background (a theme's
                        // accent is, in general, not its own foreground).
                        // `fg` is the one color the theme guarantees
                        // contrasts its surface, which is the closest
                        // available guarantee here.
                        let flashing = row.selected && vm.reset_flash;
                        let row_x = pad - 8.0;
                        let row_view = make_ax_row(
                            NSRect::new(
                                NSPoint::new(row_x, from_top(card_h, y_top, srow_h)),
                                NSSize::new(card_w - pad * 2.0 + 16.0, srow_h),
                            ),
                            &settings_row_ax_label(row),
                            row.selected,
                        );
                        if row.selected && !row_view.is_null() {
                            let bg_color = if flashing {
                                colors.accent
                            } else {
                                colors.selected_bg
                            };
                            tint_layer(row_view, ns_color(bg_color, 1.0), 6.0);
                        }
                        let container = if row_view.is_null() { effect } else { row_view };
                        let label = make_label(
                            &row.label,
                            system_font(12.5, WEIGHT_REGULAR),
                            if row.selected && vm.settings_focused && !flashing {
                                accent
                            } else {
                                fg
                            },
                            NSRect::new(
                                NSPoint::new(columns.label_x - row_x, from_top(srow_h, 4.0, 16.0)),
                                NSSize::new(columns.label_w, 16.0),
                            ),
                        );
                        if !label.is_null() {
                            let _: () = msg_send![container, addSubview: label];
                        }
                        // D-2 (authoritative, absolute pt): label x=20 w=170
                        // · badge x=172 w=70 (right edge 242) · value
                        // x=250 (pad+230, unchanged below). The badge is
                        // right-aligned, so its wide frame only grows into
                        // the label gap (longest label, "Background Blur
                        // Radius", measures 144pt → ends at x=164); an
                        // NSTextField needs 64pt for "ON LAUNCH" at 9.5pt
                        // semibold (sizeToFit, cell padding included), so
                        // anything narrower ellipsizes to "ON L…".
                        let badge_color = if flashing {
                            fg
                        } else {
                            match row.liveness {
                                Liveness::Live => accent,
                                Liveness::OnSave | Liveness::OnLaunch => muted,
                            }
                        };
                        if let Some((badge_x, badge_w)) = columns.badge {
                            let badge = make_label(
                                row.liveness.badge_text(),
                                system_font(9.5, WEIGHT_SEMIBOLD),
                                badge_color,
                                NSRect::new(
                                    NSPoint::new(badge_x - row_x, from_top(srow_h, 4.0, 14.0)),
                                    NSSize::new(badge_w, 14.0),
                                ),
                            );
                            if !badge.is_null() {
                                set_alignment(badge, ALIGN_RIGHT);
                                let _: () = msg_send![container, addSubview: badge];
                            }
                        }
                        // SET-2: an edit Save would write carries a dot
                        // just left of its value — neutral ink, it is not
                        // urgent, and the title row counts them.
                        if row.touched {
                            let dot = make_label(
                                "\u{25cf}",
                                system_font(8.0, WEIGHT_REGULAR),
                                fg,
                                NSRect::new(
                                    NSPoint::new(
                                        columns.value_x - 10.0 - row_x,
                                        from_top(srow_h, 6.0, 12.0),
                                    ),
                                    NSSize::new(9.0, 12.0),
                                ),
                            );
                            if !dot.is_null() {
                                let _: () = msg_send![container, addSubview: dot];
                            }
                        }
                        // Beside the value, the note that matters most: a
                        // value Save refuses (danger, SET-4), a row
                        // Glassmorphism sets (SET-10), else the restart note.
                        let (note, note_color) = if row.invalid {
                            (Some(INVALID_VALUE_NOTE), danger)
                        } else if row.glass_managed {
                            (Some(GLASS_MANAGED_NOTE), muted)
                        } else {
                            (row.restart_reason.note(), muted)
                        };
                        let value_font = system_font(12.5, WEIGHT_REGULAR);
                        let note_font = system_font(11.0, WEIGHT_REGULAR);
                        let note_w = note.map_or(0.0, |note| {
                            label_width(note, note_font).min(columns.value_w * 0.6)
                        });
                        let value_w =
                            (columns.value_w - note_w - if note.is_some() { 6.0 } else { 0.0 })
                                .max(0.0);
                        let value_label = make_label(
                            &row.value,
                            value_font,
                            fg,
                            NSRect::new(
                                NSPoint::new(columns.value_x - row_x, from_top(srow_h, 4.0, 16.0)),
                                NSSize::new(value_w, 16.0),
                            ),
                        );
                        if !value_label.is_null() {
                            // SET-9: while typing, keep the caret end.
                            if row.editing && row.value.ends_with('|') {
                                truncate_head(value_label);
                            }
                            let _: () = msg_send![container, addSubview: value_label];
                        }
                        if let Some(note) = note {
                            let shown_w = label_width(&row.value, value_font).min(value_w);
                            let note_label = make_label(
                                note,
                                note_font,
                                if flashing { fg } else { note_color },
                                NSRect::new(
                                    NSPoint::new(
                                        columns.value_x + shown_w + 6.0 - row_x,
                                        from_top(srow_h, 5.0, 15.0),
                                    ),
                                    NSSize::new(note_w, 15.0),
                                ),
                            );
                            if !note_label.is_null() {
                                let _: () = msg_send![container, addSubview: note_label];
                            }
                        }
                        if !row_view.is_null() {
                            let _: () = msg_send![effect, addSubview: row_view];
                            release_owned(row_view);
                        }
                    }
                }
                // R-6/SET-8: two wrapped lines directly above the error
                // band (when there is one) and the footer. On a narrow card
                // the badge column is gone, so the selected row's apply
                // timing leads its description instead.
                let error_h = if vm.error.is_some() {
                    SETTINGS_ERROR_H
                } else {
                    0.0
                };
                let description_y = card_h - footer_h - error_h - description_h;
                let timing = vm
                    .rows
                    .iter()
                    .find(|row| row.selected)
                    .filter(|_| settings_columns(card_w).badge.is_none())
                    .map(|row| row.liveness.badge_text());
                let description_text = match timing {
                    Some(timing) if !vm.selected_description.is_empty() => {
                        format!("{timing} \u{b7} {}", vm.selected_description)
                    }
                    _ => vm.selected_description.to_string(),
                };
                let description = make_wrapping_label(
                    &description_text,
                    system_font(12.0, WEIGHT_REGULAR),
                    muted,
                    NSRect::new(
                        NSPoint::new(pad, from_top(card_h, description_y, description_h - 2.0)),
                        NSSize::new(card_w - pad * 2.0, description_h - 2.0),
                    ),
                    2,
                );
                if !description.is_null() {
                    let _: () = msg_send![effect, addSubview: description];
                }
            }
        }

        // SET-6/SET-4: a failed or refused save gets its own band above the
        // footer — danger ink, a leading glyph so it is not colour alone,
        // wrapped rather than cut — and the key hints stay below it.
        if let Some(error) = &vm.error {
            let band = make_wrapping_label(
                &format!("\u{26a0} {error}"),
                system_font(12.0, WEIGHT_MEDIUM),
                danger,
                NSRect::new(
                    NSPoint::new(
                        pad,
                        from_top(
                            card_h,
                            card_h - footer_h - SETTINGS_ERROR_H + 4.0,
                            SETTINGS_ERROR_H - 8.0,
                        ),
                    ),
                    NSSize::new(card_w - pad * 2.0, SETTINGS_ERROR_H - 8.0),
                ),
                4,
            );
            if !band.is_null() {
                let _: () = msg_send![effect, addSubview: band];
            }
        }

        // Footer: the key hints, optional ones dropped to fit; the
        // required ones wrap onto a second line rather than being cut.
        let footer_font = system_font(11.0, WEIGHT_REGULAR);
        let (footer_text, two_lines) =
            fit_footer_hints(&vm.footer, card_w - pad * 2.0, footer_font);
        let footer = if two_lines {
            make_wrapping_label(
                &footer_text,
                footer_font,
                muted,
                NSRect::new(
                    NSPoint::new(pad, 4.0),
                    NSSize::new(card_w - pad * 2.0, 28.0),
                ),
                2,
            )
        } else {
            make_label(
                &footer_text,
                footer_font,
                muted,
                NSRect::new(
                    NSPoint::new(pad, 12.0),
                    NSSize::new(card_w - pad * 2.0, 15.0),
                ),
            )
        };
        if !footer.is_null() {
            let _: () = msg_send![effect, addSubview: footer];
        }
        apply_modal_ax_actions(view, root, ax);
    }
}

// -----------------------------------------------------------------------
// process monitor (panel-metrics-view)
// -----------------------------------------------------------------------

/// Column x-offsets (points, relative to the card's left padding) for the
/// process-monitor table — process name / CPU / memory / process count /
/// elapsed / location, matching the wgpu path's header order.
const PM_COL_PROCESS_X: f64 = 0.0;
const PM_COL_CPU_X: f64 = 150.0;
const PM_COL_MEM_X: f64 = 210.0;
const PM_COL_PROC_X: f64 = 290.0;
const PM_COL_ELAPSED_X: f64 = 330.0;
const PM_COL_LOCATION_X: f64 = 410.0;
const PM_ROW_H: f64 = 20.0;

pub(in crate::macos_overlay) fn rebuild_process_monitor(
    window: &Window,
    model: Option<(ProcessMonitorViewModel, PaneRectPt)>,
    colors: &OverlayColors,
    ax: &ModalAxActions,
) {
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        let Some((vm, pane)) = model else {
            remove_modal_subview(view, ID_PROCESS_MONITOR, ax);
            return;
        };

        let pad = 20.0;
        let card_w = (PM_COL_LOCATION_X + 180.0 + pad * 2.0)
            .min(pane.w - 32.0)
            .max(320.0);
        let title_h = 24.0;
        let hint_h = 16.0;
        let header_h = 20.0;
        let footer_gap = 12.0;
        let rows_h = vm.rows.len().max(1) as f64 * PM_ROW_H;
        let card_h = (pad * 2.0 + title_h + hint_h + header_h + rows_h + footer_gap)
            .min((pane.h - 24.0).max(160.0));

        let card_frame = NSRect::new(
            NSPoint::new(
                (pane.w - card_w) / 2.0,
                from_top(pane.h, (pane.h - card_h) / 2.0, card_h),
            ),
            NSSize::new(card_w, card_h),
        );
        let title_text = format!("Process Monitor \u{b7} sort: {}", vm.sort_label);
        let (root, effect) = card_for(
            view,
            ID_PROCESS_MONITOR,
            pane,
            true,
            card_frame,
            MATERIAL_POPOVER,
            colors,
            CARD_RADIUS,
            Some(&title_text),
        );
        if root.is_null() || effect.is_null() {
            return;
        }

        let fg = ns_color(colors.surface_fg, 1.0);
        let muted = ns_color(colors.muted, 1.0);
        let accent = ns_color(colors.accent, 1.0);

        let title = make_label(
            &title_text,
            system_font(15.0, WEIGHT_SEMIBOLD),
            fg,
            NSRect::new(
                NSPoint::new(pad, from_top(card_h, 16.0, 20.0)),
                NSSize::new(card_w - pad * 2.0, 20.0),
            ),
        );
        if !title.is_null() {
            let _: () = msg_send![effect, addSubview: title];
        }
        let hint = make_label(
            "\u{2191}\u{2193} select \u{b7} Enter jump \u{b7} s sort \u{b7} Esc close",
            system_font(11.0, WEIGHT_REGULAR),
            muted,
            NSRect::new(
                NSPoint::new(pad, from_top(card_h, 16.0 + title_h, hint_h)),
                NSSize::new(card_w - pad * 2.0, hint_h),
            ),
        );
        if !hint.is_null() {
            let _: () = msg_send![effect, addSubview: hint];
        }

        let header_y = 16.0 + title_h + hint_h;
        let mono_header = system_font(11.0, WEIGHT_SEMIBOLD);
        // A narrow card drops the columns it has no room for, from the
        // right, instead of drawing them past its edge; each row's
        // accessibility label still carries every field.
        let available = card_w - pad * 2.0;
        let fits = |x: f64, w: f64| {
            crate::macos_overlay::model::process_monitor_column_width(x, w, available)
        };
        for (label, x, w, align) in [
            (
                "PROCESS",
                PM_COL_PROCESS_X,
                PM_COL_CPU_X - PM_COL_PROCESS_X,
                ALIGN_LEFT,
            ),
            (
                "CPU",
                PM_COL_CPU_X,
                PM_COL_MEM_X - PM_COL_CPU_X,
                ALIGN_RIGHT,
            ),
            (
                "MEM",
                PM_COL_MEM_X,
                PM_COL_PROC_X - PM_COL_MEM_X,
                ALIGN_RIGHT,
            ),
            (
                "N",
                PM_COL_PROC_X,
                PM_COL_ELAPSED_X - PM_COL_PROC_X,
                ALIGN_RIGHT,
            ),
            (
                "ELAPSED",
                PM_COL_ELAPSED_X,
                PM_COL_LOCATION_X - PM_COL_ELAPSED_X,
                ALIGN_RIGHT,
            ),
            (
                "LOCATION",
                PM_COL_LOCATION_X,
                card_w - pad * 2.0 - PM_COL_LOCATION_X,
                ALIGN_LEFT,
            ),
        ]
        .into_iter()
        .filter_map(|(text, x, w, align)| fits(x, w).map(|w| (text, x, w, align)))
        {
            let field = make_label(
                label,
                mono_header,
                muted,
                NSRect::new(
                    NSPoint::new(pad + x, from_top(card_h, header_y, header_h)),
                    NSSize::new(w, header_h),
                ),
            );
            if !field.is_null() {
                set_alignment(field, align);
                let _: () = msg_send![effect, addSubview: field];
            }
        }

        let rows_top = header_y + header_h;
        let row_font = monospace_font(12.0);
        for (i, row) in vm.rows.iter().enumerate() {
            let y = rows_top + i as f64 * PM_ROW_H;
            let row_x = pad - 8.0;
            let row_view = make_ax_row(
                NSRect::new(
                    NSPoint::new(row_x, from_top(card_h, y, PM_ROW_H)),
                    NSSize::new(card_w - pad * 2.0 + 16.0, PM_ROW_H),
                ),
                &process_monitor_row_ax_label(row),
                row.selected,
            );
            let container = if row_view.is_null() { effect } else { row_view };
            let text_color = if row.selected { accent } else { fg };
            for (text, x, w, align) in [
                (
                    row.process.as_str(),
                    PM_COL_PROCESS_X,
                    PM_COL_CPU_X - PM_COL_PROCESS_X,
                    ALIGN_LEFT,
                ),
                (
                    row.cpu.as_str(),
                    PM_COL_CPU_X,
                    PM_COL_MEM_X - PM_COL_CPU_X,
                    ALIGN_RIGHT,
                ),
                (
                    row.mem.as_str(),
                    PM_COL_MEM_X,
                    PM_COL_PROC_X - PM_COL_MEM_X,
                    ALIGN_RIGHT,
                ),
                (
                    row.proc_count.as_str(),
                    PM_COL_PROC_X,
                    PM_COL_ELAPSED_X - PM_COL_PROC_X,
                    ALIGN_RIGHT,
                ),
                (
                    row.elapsed.as_str(),
                    PM_COL_ELAPSED_X,
                    PM_COL_LOCATION_X - PM_COL_ELAPSED_X,
                    ALIGN_RIGHT,
                ),
                (
                    row.location.as_str(),
                    PM_COL_LOCATION_X,
                    card_w - pad * 2.0 - PM_COL_LOCATION_X,
                    ALIGN_LEFT,
                ),
            ]
            .into_iter()
            .filter_map(|(text, x, w, align)| fits(x, w).map(|w| (text, x, w, align)))
            {
                let field = make_label(
                    text,
                    row_font,
                    text_color,
                    NSRect::new(NSPoint::new(pad + x - row_x, 0.0), NSSize::new(w, PM_ROW_H)),
                );
                if !field.is_null() {
                    set_alignment(field, align);
                    let _: () = msg_send![container, addSubview: field];
                }
            }
            if !row_view.is_null() {
                let _: () = msg_send![effect, addSubview: row_view];
                release_owned(row_view);
            }
        }
        apply_modal_ax_actions(view, root, ax);
    }
}

// -----------------------------------------------------------------------
// confirm dialog
// -----------------------------------------------------------------------

pub(in crate::macos_overlay) fn rebuild_confirm(
    window: &Window,
    model: Option<(&ConfirmDialogSnapshot, PaneRectPt)>,
    colors: &OverlayColors,
    ax: &ModalAxActions,
) {
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        let Some((snap, pane)) = model else {
            remove_modal_subview(view, ID_CONFIRM, ax);
            return;
        };

        let card_w = 420.0_f64.min(pane.w - 32.0).max(240.0);
        // The message wraps rather than being cut at the right: what a
        // close loses comes first in it, the key hint below it last.
        let text_w = card_w - 32.0;
        let message_font = system_font(13.5, WEIGHT_SEMIBOLD);
        let hint_font = system_font(11.5, WEIGHT_REGULAR);
        let geometry = crate::macos_overlay::model::ConfirmCardGeometry::new(
            wrapped_text_height(&snap.message, message_font, text_w),
            wrapped_text_height(&snap.hint, hint_font, text_w),
            pane.h,
        );
        let card_h = geometry.card_h;
        let card_frame = NSRect::new(
            NSPoint::new(
                (pane.w - card_w) / 2.0,
                from_top(pane.h, (pane.h * 0.30).min(pane.h - card_h), card_h),
            ),
            NSSize::new(card_w, card_h),
        );
        let (root, effect) = card_for(
            view,
            ID_CONFIRM,
            pane,
            true,
            card_frame,
            MATERIAL_POPOVER,
            colors,
            CARD_RADIUS,
            Some(&snap.message),
        );
        if root.is_null() || effect.is_null() {
            return;
        }

        let message = make_wrapping_label(
            &snap.message,
            message_font,
            ns_color(colors.surface_fg, 1.0),
            NSRect::new(
                NSPoint::new(
                    16.0,
                    from_top(card_h, geometry.message_top, geometry.message_h),
                ),
                NSSize::new(text_w, geometry.message_h),
            ),
            0,
        );
        if !message.is_null() {
            set_alignment(message, ALIGN_LEFT);
            let _: () = msg_send![effect, addSubview: message];
        }
        let hint = make_wrapping_label(
            &snap.hint,
            hint_font,
            ns_color(colors.muted, 1.0),
            NSRect::new(
                NSPoint::new(16.0, from_top(card_h, geometry.hint_top, geometry.hint_h)),
                NSSize::new(text_w, geometry.hint_h),
            ),
            0,
        );
        if !hint.is_null() {
            set_alignment(hint, ALIGN_CENTER);
            let _: () = msg_send![effect, addSubview: hint];
        }
        apply_modal_ax_actions(view, root, ax);
    }
}

// -----------------------------------------------------------------------
// "Set Tab Title" prompt
// -----------------------------------------------------------------------

pub(in crate::macos_overlay) fn rebuild_title_prompt(
    window: &Window,
    model: Option<(&str, PaneRectPt)>,
    colors: &OverlayColors,
    ax: &ModalAxActions,
) {
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        let Some((input, pane)) = model else {
            remove_modal_subview(view, ID_TITLE_PROMPT, ax);
            return;
        };

        let card_w = TITLE_PROMPT_WIDTH.min(pane.w - 32.0).max(240.0);
        // The key hint wraps rather than losing "Esc to cancel" on a narrow
        // card; the card grows downward by what it needs, so its top (and
        // the IME caret anchored to it) stays where the model puts it.
        let hint_font = system_font(11.5, WEIGHT_REGULAR);
        let hint_h = wrapped_text_height(
            crate::macos_overlay::TITLE_PROMPT_HINT,
            hint_font,
            card_w - CARD_PAD_H * 2.0,
        )
        .max(15.0);
        let card_h = TITLE_PROMPT_H + (hint_h - 15.0);
        let card_top = (pane.h * 0.30).min(pane.h - TITLE_PROMPT_H);
        let card_frame = NSRect::new(
            NSPoint::new((pane.w - card_w) / 2.0, from_top(pane.h, card_top, card_h)),
            NSSize::new(card_w, card_h),
        );
        let (root, effect) = card_for(
            view,
            ID_TITLE_PROMPT,
            pane,
            true,
            card_frame,
            MATERIAL_POPOVER,
            colors,
            CARD_RADIUS,
            Some("Set Tab Title"),
        );
        if root.is_null() || effect.is_null() {
            return;
        }

        let title = make_label(
            "Set Tab Title",
            system_font(13.5, WEIGHT_SEMIBOLD),
            ns_color(colors.surface_fg, 1.0),
            NSRect::new(
                NSPoint::new(CARD_PAD_H, from_top(card_h, 14.0, 18.0)),
                NSSize::new(card_w - CARD_PAD_H * 2.0, 18.0),
            ),
        );
        if !title.is_null() {
            set_alignment(title, ALIGN_CENTER);
            let _: () = msg_send![effect, addSubview: title];
        }
        // Input row: live text with a trailing accent caret, mirroring the
        // palette's query row.
        let text = format!("{input}\u{258f}");
        let caret_pos = text.chars().count() - 1;
        let input_label = make_match_label(
            &text,
            &[caret_pos],
            15.0,
            ns_color(colors.surface_fg, 1.0),
            ns_color(colors.accent, 1.0),
            NSRect::new(
                NSPoint::new(CARD_PAD_H, from_top(card_h, 40.0, 20.0)),
                NSSize::new(card_w - CARD_PAD_H * 2.0, 20.0),
            ),
        );
        if !input_label.is_null() {
            set_alignment(input_label, ALIGN_CENTER);
            apply_text_field_ax(input_label, "Tab Title", input, None);
            let _: () = msg_send![effect, addSubview: input_label];
        }
        let hint = make_wrapping_label(
            crate::macos_overlay::TITLE_PROMPT_HINT,
            hint_font,
            ns_color(colors.muted, 1.0),
            NSRect::new(
                NSPoint::new(CARD_PAD_H, from_top(card_h, 72.0, hint_h)),
                NSSize::new(card_w - CARD_PAD_H * 2.0, hint_h),
            ),
            0,
        );
        if !hint.is_null() {
            set_alignment(hint, ALIGN_CENTER);
            let _: () = msg_send![effect, addSubview: hint];
        }
        apply_modal_ax_actions(view, root, ax);
    }
}

// -----------------------------------------------------------------------
// resize toast
// -----------------------------------------------------------------------

pub(in crate::macos_overlay) fn rebuild_toast(
    window: &Window,
    toast: Option<(&str, crate::macos_overlay::ToastTone)>,
    colors: &OverlayColors,
) {
    use crate::macos_overlay::ToastTone;
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        let Some((text, tone)) = toast else {
            remove_subview(view, ID_TOAST);
            return;
        };
        let text = tone.display_text(text);
        let text = text.as_str();
        let bounds: NSRect = msg_send![view, bounds];
        // OVL-1: sized from the measured text (CJK included), never wider
        // than the window; a message that does not fit wraps onto a second
        // line instead of running past both edges.
        let font = mono_digit_font(13.0);
        let max_w = crate::macos_overlay::model::toast_max_width(bounds.size.width);
        let text_w = label_width(text, font);
        let two_lines = text_w + 36.0 > max_w;
        let pill_w = (text_w + 36.0).clamp(72.0, max_w);
        let pill_h = if two_lines { 52.0 } else { 34.0 };
        let pane = PaneRectPt {
            x: (bounds.size.width - pill_w) / 2.0,
            y: (bounds.size.height - pill_h) / 2.0,
            w: pill_w,
            h: pill_h,
        };
        let card_frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(pill_w, pill_h));
        // No scrim: the toast is informational, not modal. Reused in place
        // like the other cards, so the pill's text updating during a
        // window-resize drag doesn't re-pop the blur every frame.
        let (root, effect) = card_for(
            view,
            ID_TOAST,
            pane,
            false,
            card_frame,
            MATERIAL_HUD_WINDOW,
            colors,
            pill_h / 2.0,
            None,
        );
        if root.is_null() || effect.is_null() {
            return;
        }

        let ink = match tone {
            ToastTone::Error => colors.danger,
            ToastTone::Readout | ToastTone::Notice => colors.surface_fg,
        };
        let label = if two_lines {
            make_wrapping_label(
                text,
                font,
                ns_color(ink, 1.0),
                NSRect::new(
                    NSPoint::new(12.0, from_top(pill_h, 9.0, 34.0)),
                    NSSize::new(pill_w - 24.0, 34.0),
                ),
                2,
            )
        } else {
            make_label(
                text,
                font,
                ns_color(ink, 1.0),
                NSRect::new(
                    NSPoint::new(8.0, from_top(pill_h, 9.0, 16.0)),
                    NSSize::new(pill_w - 16.0, 16.0),
                ),
            )
        };
        if !label.is_null() {
            set_alignment(label, ALIGN_CENTER);
            let _: () = msg_send![effect, addSubview: label];
        }
        // Spoken once per new message; the resize readout stays silent.
        match tone {
            ToastTone::Error => post_ax_announcement(root, text, true),
            ToastTone::Notice => post_ax_announcement(root, text, false),
            ToastTone::Readout => {}
        }
    }
}

// -----------------------------------------------------------------------
// scratch terminal badge (kaizen cycle 2)
// -----------------------------------------------------------------------

/// Fixed margin (points) between the badge's top edge and the popup
/// window's top edge — unlike the resize toast (vertically centered), this
/// badge sits at the top so it reads as window chrome rather than
/// transient feedback (it floats over the top rows, display-only).
const SCRATCH_BADGE_TOP_MARGIN: f64 = 8.0;
const SCRATCH_BADGE_HEIGHT: f64 = 24.0;
/// Must match `scratch_terminal::SCRATCH_TERMINAL_LABEL_PREFIX` exactly —
/// the accent/semibold run below covers exactly this many leading chars of
/// the formatted label.
const SCRATCH_BADGE_PREFIX: &str = "Scratch Terminal";

/// Sync the scratch terminal popup's persistent identity badge: a small
/// top-anchored pill reading "Scratch Terminal — <cwd>" (already formatted
/// by `scratch_terminal_badge_label`, including tilde-collapse and tail
/// truncation) — `None` removes it. Display-only, same non-modal contract
/// as `rebuild_toast`, but positioned at the top rather than centered and
/// left showing for the popup's whole lifetime rather than fading (the
/// caller passes `Some` every redraw while the popup is shown).
pub(in crate::macos_overlay) fn rebuild_scratch_badge(
    window: &Window,
    text: Option<&str>,
    colors: &OverlayColors,
) {
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        let Some(text) = text else {
            remove_subview(view, ID_SCRATCH_BADGE);
            return;
        };
        let bounds: NSRect = msg_send![view, bounds];
        // Proportional system font (not `mono_digit_font` — this is a label,
        // not shifting digits), so the per-char width is a rougher estimate
        // than the toast's; generous padding absorbs it.
        let pill_w = (text.chars().count() as f64 * 6.5 + 32.0).max(96.0);
        let pill_h = SCRATCH_BADGE_HEIGHT;
        let pane = PaneRectPt {
            x: (bounds.size.width - pill_w) / 2.0,
            y: SCRATCH_BADGE_TOP_MARGIN,
            w: pill_w,
            h: pill_h,
        };
        let card_frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(pill_w, pill_h));
        let (root, effect) = card_for(
            view,
            ID_SCRATCH_BADGE,
            pane,
            false,
            card_frame,
            MATERIAL_HUD_WINDOW,
            colors,
            pill_h / 2.0,
            None,
        );
        if root.is_null() || effect.is_null() {
            return;
        }

        // The "Scratch Terminal" prefix renders accent + semibold (brand
        // book: the UI accent for the identity cue), the " — <cwd>" remainder in
        // the normal low-contrast surface foreground.
        let prefix_chars = SCRATCH_BADGE_PREFIX
            .chars()
            .count()
            .min(text.chars().count());
        let label = make_match_label(
            text,
            &(0..prefix_chars).collect::<Vec<_>>(),
            11.0,
            ns_color(colors.surface_fg, 1.0),
            ns_color(colors.accent, 1.0),
            NSRect::new(
                NSPoint::new(10.0, from_top(pill_h, 4.5, 15.0)),
                NSSize::new(pill_w - 20.0, 15.0),
            ),
        );
        if !label.is_null() {
            set_alignment(label, ALIGN_CENTER);
            let _: () = msg_send![effect, addSubview: label];
        }
    }
}

// -----------------------------------------------------------------------
// child-exited bars (Ghostty 1.4.0's `ChildExitedMessageBar`)
// -----------------------------------------------------------------------

/// The system colors Ghostty's bar uses, which follow the appearance.
#[derive(Clone, Copy)]
enum SystemColor {
    Red,
    Label,
}

unsafe fn system_color(color: SystemColor) -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSColor") else {
        return std::ptr::null_mut();
    };
    unsafe {
        match color {
            SystemColor::Red => msg_send![class, systemRedColor],
            SystemColor::Label => msg_send![class, labelColor],
        }
    }
}

/// Replace every pane's child-exited bar with `bars`. Like Ghostty's error
/// level, the bar is half-opaque system red and the text the primary label
/// color. Display-only, and kept beneath the modal overlays: each bar is
/// added below every other subview.
pub(in crate::macos_overlay) fn rebuild_child_exited_bars(
    window: &Window,
    bars: &[ChildExitedBar],
) {
    let view = content_view(window);
    if view.is_null() {
        return;
    }
    unsafe {
        loop {
            let old = find_subview(view, ID_CHILD_EXITED);
            if old.is_null() {
                break;
            }
            let _: () = msg_send![old, removeFromSuperview];
        }
        let ident = NSString::from_str(ID_CHILD_EXITED);
        for bar in bars {
            let frame = frame_in_view(view, bar.rect);
            let root = make_view(frame);
            if root.is_null() {
                continue;
            }
            let _: () = msg_send![root, setIdentifier: &*ident];
            let red = system_color(SystemColor::Red);
            let background = if red.is_null() {
                red
            } else {
                msg_send![red, colorWithAlphaComponent: 0.5f64]
            };
            tint_layer(root, background, 0.0);
            let text_color = system_color(SystemColor::Label);
            let line_h = ChildExitedBar::line_h(bar.font_size);
            let label = make_match_label(
                &bar.text,
                &bar.bold.clone().collect::<Vec<_>>(),
                bar.font_size,
                text_color,
                text_color,
                NSRect::new(
                    NSPoint::new(ChildExitedBar::PAD_H, ChildExitedBar::PAD_V),
                    NSSize::new((bar.rect.w - 2.0 * ChildExitedBar::PAD_H).max(0.0), line_h),
                ),
            );
            if !label.is_null() {
                set_alignment(label, ALIGN_CENTER);
                let _: () = msg_send![root, addSubview: label];
            }
            let null: *mut AnyObject = std::ptr::null_mut();
            let _: () =
                msg_send![view, addSubview: root, positioned: NS_WINDOW_BELOW, relativeTo: null];
            release_owned(root);
        }
    }
}

/// `NSWindowOrderingMode.below`.
const NS_WINDOW_BELOW: isize = -1;

#[cfg(test)]
mod tests {
    use super::*;

    // The confirm card measures its message wrapped at the card's text
    // width: a close confirmation longer than a line takes several, which
    // the card then grows to hold (`ConfirmCardGeometry`).
    #[test]
    fn a_long_confirmation_measures_taller_than_one_line() {
        let font = unsafe { system_font(13.5, WEIGHT_SEMIBOLD) };
        let short = unsafe { wrapped_text_height("Close tab?", font, 208.0) };
        let long = unsafe {
            wrapped_text_height(
                "Stops claude, cargo and 2 more. Close tab \u{201C}api-refactor \
                 日本語のタイトル\u{201D}?",
                font,
                208.0,
            )
        };
        assert!(short > 0.0 && short < 24.0, "{short}");
        assert!(long >= short * 2.0, "{short} {long}");
    }

    // At the narrowest title-prompt card (240pt, 208pt of text) its key hint
    // takes a second line instead of losing "Esc to cancel" at the right.
    #[test]
    fn the_title_prompt_hint_wraps_on_the_narrowest_card() {
        let font = unsafe { system_font(11.5, WEIGHT_REGULAR) };
        let hint = crate::macos_overlay::TITLE_PROMPT_HINT;
        let wide = unsafe { wrapped_text_height(hint, font, 420.0 - CARD_PAD_H * 2.0) };
        let narrow = unsafe { wrapped_text_height(hint, font, 240.0 - CARD_PAD_H * 2.0) };
        assert!(wide <= 16.0, "{wide}");
        assert!(narrow > wide, "{wide} {narrow}");
    }
}
