//! App-level commands that must not be encoded as terminal input.

mod command;
mod key_token;
mod keybind;
mod mirror_route;
mod spawn;

#[cfg(test)]
mod tests;

pub use command::{
    AppCommand, CopyModeAction, FloatAction, FontSizeAction, SearchAction, TerminalAction,
    ViewportScroll,
};
#[cfg(test)]
pub(crate) use key_token::KeybindParseError;
#[cfg(test)]
pub(crate) use keybind::KeyBinding;
pub(crate) use keybind::KeybindEngine;
pub(crate) use keybind::command_from_applescript_action;
pub(crate) use keybind::command_from_keybind_action;
pub(crate) use keybind::is_valid_keybind_chord;
pub(crate) use mirror_route::{HostChange, MirrorRoute};
pub use spawn::SpawnCommand;
pub(crate) use spawn::spawn_in_background;
