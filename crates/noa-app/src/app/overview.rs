//! Tab-overview subsystem — `App` methods for the exposé-style tab
//! grid: showing/hiding the in-window overview overlay, thumbnail
//! rendering, chrome/label textures, selection, and search.

mod drag;
mod interaction;
mod layout;
mod lifecycle;
mod render;

pub(super) use interaction::{OverviewCommandRoute, overview_command_route};
