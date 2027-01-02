//! Every key the config file accepts, in one list.
//!
//! The parser rejects a key that is not here, the importer keeps exactly the
//! keys that are, and the writer asks it whether a key is repeatable. Tests
//! check the list against the parser (each key has an arm), `+show-config`
//! (each key is printed and reads back) and `docs/CONFIGURATION.md` (each key
//! is documented, checked in `noa-app`, which embeds that file). Adding a key
//! starts here; those tests name each other place it must reach.

/// How repeated lines of a key combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// The last line wins.
    Scalar,
    /// Every line adds an entry, in order; an empty value resets the list.
    Repeatable,
}

/// One accepted config key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    pub name: &'static str,
    pub kind: KeyKind,
}

impl KeySpec {
    const fn new(name: &'static str, kind: KeyKind) -> Self {
        Self { name, kind }
    }
}

/// Every accepted key under its current name, sorted by name.
pub const KEYS: &[KeySpec] = &[
    KeySpec::new("abnormal-command-exit-runtime", KeyKind::Scalar),
    KeySpec::new("adjust-cursor-height", KeyKind::Scalar),
    KeySpec::new("adjust-cursor-thickness", KeyKind::Scalar),
    KeySpec::new("alpha-blending", KeyKind::Scalar),
    KeySpec::new("audible-bell", KeyKind::Scalar),
    KeySpec::new("audible-bell-dock-bounce", KeyKind::Scalar),
    KeySpec::new("audible-bell-when-unfocused", KeyKind::Scalar),
    KeySpec::new("auto-approve", KeyKind::Scalar),
    KeySpec::new("auto-approve-trust", KeyKind::Scalar),
    KeySpec::new("background", KeyKind::Scalar),
    KeySpec::new("background-blur-radius", KeyKind::Scalar),
    KeySpec::new("background-image", KeyKind::Scalar),
    KeySpec::new("background-image-fit", KeyKind::Scalar),
    KeySpec::new("background-image-interval", KeyKind::Scalar),
    KeySpec::new("background-image-opacity", KeyKind::Scalar),
    KeySpec::new("background-image-position", KeyKind::Scalar),
    KeySpec::new("background-image-repeat", KeyKind::Scalar),
    KeySpec::new("background-opacity", KeyKind::Scalar),
    KeySpec::new("client-remote", KeyKind::Scalar),
    KeySpec::new("client-token", KeyKind::Scalar),
    KeySpec::new("client-token-file", KeyKind::Scalar),
    KeySpec::new("clipboard-paste-protection", KeyKind::Scalar),
    KeySpec::new("clipboard-read", KeyKind::Scalar),
    KeySpec::new("clipboard-write", KeyKind::Scalar),
    KeySpec::new("clipboard-write-limit-bytes", KeyKind::Scalar),
    KeySpec::new("command", KeyKind::Scalar),
    KeySpec::new("command-palette-entry", KeyKind::Repeatable),
    KeySpec::new("config-file", KeyKind::Repeatable),
    KeySpec::new("confirm-quit", KeyKind::Scalar),
    KeySpec::new("copy-on-select", KeyKind::Scalar),
    KeySpec::new("cursor-animation", KeyKind::Scalar),
    KeySpec::new("cursor-click-to-move", KeyKind::Scalar),
    KeySpec::new("cursor-color", KeyKind::Scalar),
    KeySpec::new("cursor-color-unfocused", KeyKind::Scalar),
    KeySpec::new("cursor-opacity", KeyKind::Scalar),
    KeySpec::new("cursor-stop-blinking-after", KeyKind::Scalar),
    KeySpec::new("cursor-style", KeyKind::Scalar),
    KeySpec::new("cursor-style-blink", KeyKind::Scalar),
    KeySpec::new("cursor-style-unfocused", KeyKind::Scalar),
    KeySpec::new("cursor-text", KeyKind::Scalar),
    KeySpec::new("ember", KeyKind::Scalar),
    KeySpec::new("ember-idle-after", KeyKind::Scalar),
    KeySpec::new("env", KeyKind::Repeatable),
    KeySpec::new("file-link-editor", KeyKind::Scalar),
    KeySpec::new("font-family", KeyKind::Repeatable),
    KeySpec::new("font-family-bold", KeyKind::Repeatable),
    KeySpec::new("font-family-bold-italic", KeyKind::Repeatable),
    KeySpec::new("font-family-italic", KeyKind::Repeatable),
    KeySpec::new("font-feature", KeyKind::Repeatable),
    KeySpec::new("font-size", KeyKind::Scalar),
    KeySpec::new("font-synthetic-style", KeyKind::Scalar),
    KeySpec::new("font-thicken", KeyKind::Scalar),
    KeySpec::new("font-thicken-strength", KeyKind::Scalar),
    KeySpec::new("font-variation", KeyKind::Repeatable),
    KeySpec::new("font-variation-bold", KeyKind::Repeatable),
    KeySpec::new("font-variation-bold-italic", KeyKind::Repeatable),
    KeySpec::new("font-variation-italic", KeyKind::Repeatable),
    KeySpec::new("foreground", KeyKind::Scalar),
    KeySpec::new("glassmorphism", KeyKind::Scalar),
    KeySpec::new("image-storage-limit", KeyKind::Scalar),
    KeySpec::new("initial-command", KeyKind::Scalar),
    KeySpec::new("keybind", KeyKind::Repeatable),
    KeySpec::new("link-osc8", KeyKind::Scalar),
    KeySpec::new("macos-applescript", KeyKind::Scalar),
    KeySpec::new("macos-non-native-fullscreen", KeyKind::Scalar),
    KeySpec::new("macos-option-as-alt", KeyKind::Scalar),
    KeySpec::new("macos-titlebar-proxy-icon", KeyKind::Scalar),
    KeySpec::new("macos-titlebar-style", KeyKind::Scalar),
    KeySpec::new("middle-click-action", KeyKind::Scalar),
    KeySpec::new("minimum-contrast", KeyKind::Scalar),
    KeySpec::new("mouse-scroll-multiplier", KeyKind::Scalar),
    KeySpec::new("mouse-shift-capture", KeyKind::Scalar),
    KeySpec::new("palette", KeyKind::Repeatable),
    KeySpec::new("permission-panel", KeyKind::Scalar),
    KeySpec::new("quick-terminal-animation-duration", KeyKind::Scalar),
    KeySpec::new("quick-terminal-autohide", KeyKind::Scalar),
    KeySpec::new("quick-terminal-hotkey", KeyKind::Scalar),
    KeySpec::new("quick-terminal-position", KeyKind::Scalar),
    KeySpec::new("quick-terminal-screen", KeyKind::Scalar),
    KeySpec::new("quick-terminal-size", KeyKind::Scalar),
    KeySpec::new("remote-host", KeyKind::Scalar),
    KeySpec::new("remote-hub", KeyKind::Scalar),
    KeySpec::new("remote-name", KeyKind::Scalar),
    KeySpec::new("resize-overlay", KeyKind::Scalar),
    KeySpec::new("right-click-action", KeyKind::Scalar),
    KeySpec::new("scratch-terminal-key", KeyKind::Scalar),
    KeySpec::new("scratch-terminal-size", KeyKind::Scalar),
    KeySpec::new("scrollback-compression", KeyKind::Scalar),
    KeySpec::new("scrollback-limit-bytes", KeyKind::Scalar),
    KeySpec::new("scrollback-limit-lines", KeyKind::Scalar),
    KeySpec::new("scrollback-persist", KeyKind::Scalar),
    KeySpec::new("scrollback-persist-encrypt", KeyKind::Scalar),
    KeySpec::new("scrollback-persist-limit", KeyKind::Scalar),
    KeySpec::new("scrollback-persist-max-age-days", KeyKind::Scalar),
    KeySpec::new("scrollback-persist-total-limit", KeyKind::Scalar),
    KeySpec::new("scrollbar", KeyKind::Scalar),
    KeySpec::new("selection-background", KeyKind::Scalar),
    KeySpec::new("selection-foreground", KeyKind::Scalar),
    KeySpec::new("selection-word-chars", KeyKind::Scalar),
    KeySpec::new("send-selection-send-enter", KeyKind::Scalar),
    KeySpec::new("server-bind", KeyKind::Scalar),
    KeySpec::new("server-enable", KeyKind::Scalar),
    KeySpec::new("server-port", KeyKind::Scalar),
    KeySpec::new("server-scopes", KeyKind::Scalar),
    KeySpec::new("server-token", KeyKind::Scalar),
    KeySpec::new("shell-integration", KeyKind::Scalar),
    KeySpec::new("sidebar-enabled", KeyKind::Scalar),
    KeySpec::new("sidebar-font-size", KeyKind::Scalar),
    KeySpec::new("sidebar-hotkey", KeyKind::Scalar),
    KeySpec::new("sidebar-preview-lines", KeyKind::Scalar),
    KeySpec::new("sidebar-tab-height", KeyKind::Scalar),
    KeySpec::new("sidebar-width", KeyKind::Scalar),
    KeySpec::new("tab-bar-position", KeyKind::Scalar),
    KeySpec::new("term", KeyKind::Scalar),
    KeySpec::new("theme", KeyKind::Scalar),
    KeySpec::new("title-report", KeyKind::Scalar),
    KeySpec::new("visual-bell", KeyKind::Scalar),
    KeySpec::new("vt-window-resize-allowed", KeyKind::Scalar),
    KeySpec::new("vt-xt-checksum-extension", KeyKind::Scalar),
    KeySpec::new("vt-xt-checksum-report", KeyKind::Scalar),
    KeySpec::new("window-height", KeyKind::Scalar),
    KeySpec::new("window-inherit-working-directory", KeyKind::Scalar),
    KeySpec::new("window-padding-balance", KeyKind::Scalar),
    KeySpec::new("window-padding-x", KeyKind::Scalar),
    KeySpec::new("window-padding-y", KeyKind::Scalar),
    KeySpec::new("window-save-state", KeyKind::Scalar),
    KeySpec::new("window-width", KeyKind::Scalar),
    KeySpec::new("working-directory", KeyKind::Scalar),
];

/// Older names still accepted, with the key each one sets. `+show-config`
/// prints only the current name.
pub const ALIASES: &[(&str, &str)] = &[
    // Ghostty 1.4.0 renamed `scrollback-limit`.
    ("scrollback-limit", "scrollback-limit-bytes"),
];

/// The key `name` sets: itself, or the key an older name stands for.
pub fn lookup(name: &str) -> Option<KeySpec> {
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name, |(_, key)| key);
    KEYS.binary_search_by(|spec| spec.name.cmp(name))
        .ok()
        .map(|index| KEYS[index])
}

/// Whether `name` (or the key it is an alias of) is repeatable.
pub fn is_repeatable(name: &str) -> bool {
    lookup(name).is_some_and(|spec| spec.kind == KeyKind::Repeatable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_sorted_and_unique() {
        for pair in KEYS.windows(2) {
            assert!(
                pair[0].name < pair[1].name,
                "{} before {}",
                pair[0].name,
                pair[1].name
            );
        }
    }

    #[test]
    fn aliases_name_a_key_and_are_not_keys_themselves() {
        for (alias, key) in ALIASES {
            assert!(KEYS.iter().all(|spec| spec.name != *alias), "{alias}");
            assert_eq!(lookup(alias).map(|spec| spec.name), Some(*key));
        }
    }
}
