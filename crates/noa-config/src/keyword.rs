//! Config values spelled as one of a fixed set of keywords
//! (`cursor-style = bar`, `resize-overlay = after-first`, ...).
//!
//! Each keyword type's spellings are written once, in a [`keywords!`] table
//! below, and both directions come from that table: [`ConfigKeyword::from_keyword`]
//! (the parser) and [`ConfigKeyword::keyword`] (`+show-config` and the
//! Settings panel's config writer). Before, the parser, `+show-config` and the
//! Settings panel each carried their own copy of the mapping, and the copies
//! could drift apart without any check noticing.
//!
//! The first spelling of a variant is its canonical one, the one written
//! back; any further spellings are parse-only aliases (Ghostty's older names,
//! booleans). `keyword` is an exhaustive `match`, so a new variant without a
//! spelling does not compile.

use noa_core::{CursorAnimation, PaddingBalance, UnfocusedCursorStyle};

use crate::{
    AlphaBlendingMode, BackgroundImageFit, BackgroundImagePosition, ClipboardAccess, CursorShape,
    FileLinkEditor, MacosOptionAsAlt, MacosTitlebarProxyIcon, MacosTitlebarStyle,
    MiddleClickAction, MouseShiftCapture, QuickTerminalPosition, QuickTerminalScreen,
    ResizeOverlay, RightClickAction, ScrollbackPersist, Scrollbar, SyntheticStyleMode,
    TabBarPosition, WindowSaveState,
};

/// A value written in the config as one keyword. See the module docs.
pub trait ConfigKeyword: Copy + Sized + 'static {
    /// The canonical spelling, as `+show-config` prints it and the Settings
    /// panel writes it. Parsing it gives back `self`.
    fn keyword(self) -> &'static str;
    /// The value a spelling (canonical or alias) names, or `None`.
    fn from_keyword(text: &str) -> Option<Self>;
    /// Every variant with its spellings, canonical first. Lets tests check
    /// the round trip of every variant without listing them again.
    fn spellings() -> &'static [(Self, &'static [&'static str])];
}

/// `keywords!(Type { Variant => "canonical" | "alias", ... })` implements
/// [`ConfigKeyword`] for `Type` from one table.
macro_rules! keywords {
    ($ty:ty { $($variant:ident => $canonical:literal $(| $alias:literal)*),+ $(,)? }) => {
        impl ConfigKeyword for $ty {
            fn keyword(self) -> &'static str {
                match self {
                    $(<$ty>::$variant => $canonical,)+
                }
            }

            fn from_keyword(text: &str) -> Option<Self> {
                match text {
                    $($canonical $(| $alias)* => Some(<$ty>::$variant),)+
                    _ => None,
                }
            }

            fn spellings() -> &'static [(Self, &'static [&'static str])] {
                &[$((<$ty>::$variant, &[$canonical $(, $alias)*]),)+]
            }
        }
    };
}

keywords!(ClipboardAccess {
    Deny => "deny" | "false",
    Ask => "ask",
    Allow => "allow" | "true",
});

keywords!(MouseShiftCapture {
    False => "false",
    True => "true",
    Always => "always",
    Never => "never",
});

keywords!(Scrollbar {
    System => "system",
    Never => "never",
});

// `copy-on-select = true` (Ghostty before 1.4) depends on the platform, so
// the parser handles that alias itself; see `parser::overrides`.
keywords!(crate::CopyOnSelect {
    None => "none" | "false",
    Primary => "primary",
    Clipboard => "clipboard",
    Both => "both",
});

keywords!(RightClickAction {
    ContextMenu => "context-menu",
    Paste => "paste",
    Copy => "copy",
    CopyOrPaste => "copy-or-paste",
    Ignore => "ignore",
});

keywords!(MiddleClickAction {
    PrimaryPaste => "primary-paste",
    ClipboardPaste => "clipboard-paste",
    Ignore => "ignore",
});

keywords!(FileLinkEditor {
    Default => "default",
    Code => "code",
    Cursor => "cursor",
    Zed => "zed",
    Subl => "subl",
});

keywords!(SyntheticStyleMode {
    Both => "true",
    Neither => "false",
    NoBold => "no-bold",
    NoItalic => "no-italic",
});

keywords!(AlphaBlendingMode {
    Native => "native",
    Linear => "linear",
    LinearCorrected => "linear-corrected",
});

keywords!(PaddingBalance {
    Off => "false",
    Capped => "true",
    Equal => "equal",
});

keywords!(CursorShape {
    Block => "block",
    Bar => "bar",
    Underline => "underline",
    BlockHollow => "block_hollow",
});

keywords!(UnfocusedCursorStyle {
    BlockHollow => "block_hollow",
    Block => "block",
    Bar => "bar",
    Underline => "underline",
    Hidden => "none",
});

keywords!(CursorAnimation {
    None => "none",
    Smooth => "smooth",
});

keywords!(BackgroundImagePosition {
    TopLeft => "top-left",
    TopCenter => "top-center",
    TopRight => "top-right",
    CenterLeft => "center-left",
    Center => "center",
    CenterRight => "center-right",
    BottomLeft => "bottom-left",
    BottomCenter => "bottom-center",
    BottomRight => "bottom-right",
});

keywords!(BackgroundImageFit {
    None => "none",
    Contain => "contain",
    Cover => "cover",
    Stretch => "stretch",
});

keywords!(WindowSaveState {
    Default => "default",
    Never => "never",
    Always => "always",
});

keywords!(ScrollbackPersist {
    Never => "never",
    Tail => "tail",
});

keywords!(ResizeOverlay {
    AfterFirst => "after-first",
    Always => "always",
    Never => "never",
});

// Ghostty's own spellings (`false`/`true`) are canonical, so a config Noa
// writes stays readable by Ghostty; `none`/`both` are Noa's aliases.
keywords!(MacosOptionAsAlt {
    None => "false" | "none",
    Both => "true" | "both",
    Left => "left" | "only-left",
    Right => "right" | "only-right",
});

keywords!(MacosTitlebarStyle {
    Native => "native" | "tabs",
    Transparent => "transparent",
});

keywords!(MacosTitlebarProxyIcon {
    Visible => "visible" | "true",
    Hidden => "hidden" | "false",
});

keywords!(TabBarPosition {
    Top => "top",
    Sidebar => "sidebar",
});

keywords!(QuickTerminalScreen {
    Main => "main",
    Mouse => "mouse",
    MacosMenuBar => "macos-menu-bar",
});

keywords!(QuickTerminalPosition {
    Top => "top",
    Bottom => "bottom",
    Left => "left",
    Right => "right",
    Center => "center",
});

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trips<T: ConfigKeyword + PartialEq + std::fmt::Debug>() {
        let spellings = T::spellings();
        for &(value, names) in spellings {
            assert_eq!(value.keyword(), names[0], "{value:?}: canonical spelling");
            for name in names {
                assert_eq!(T::from_keyword(name), Some(value), "{name:?}");
            }
        }
        // No spelling names two values.
        let mut all: Vec<&str> = spellings
            .iter()
            .flat_map(|(_, n)| n.iter().copied())
            .collect();
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count, "a spelling is listed twice");
        assert_eq!(T::from_keyword(""), None);
    }

    #[test]
    fn every_keyword_type_round_trips() {
        round_trips::<ClipboardAccess>();
        round_trips::<MouseShiftCapture>();
        round_trips::<Scrollbar>();
        round_trips::<crate::CopyOnSelect>();
        round_trips::<RightClickAction>();
        round_trips::<MiddleClickAction>();
        round_trips::<FileLinkEditor>();
        round_trips::<SyntheticStyleMode>();
        round_trips::<AlphaBlendingMode>();
        round_trips::<PaddingBalance>();
        round_trips::<CursorShape>();
        round_trips::<UnfocusedCursorStyle>();
        round_trips::<CursorAnimation>();
        round_trips::<BackgroundImagePosition>();
        round_trips::<BackgroundImageFit>();
        round_trips::<WindowSaveState>();
        round_trips::<ScrollbackPersist>();
        round_trips::<ResizeOverlay>();
        round_trips::<MacosOptionAsAlt>();
        round_trips::<MacosTitlebarStyle>();
        round_trips::<MacosTitlebarProxyIcon>();
        round_trips::<TabBarPosition>();
        round_trips::<QuickTerminalScreen>();
        round_trips::<QuickTerminalPosition>();
    }
}
