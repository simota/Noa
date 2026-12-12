//! A renderer for data-only repository widgets. It never starts repository
//! programs, fetches URLs, evaluates source text, or reads a control token.

pub mod args;
pub mod bridge;
pub mod catalog;
pub mod images;
pub mod render;
pub mod screen;
mod style;

#[path = "../../shared/appearance.rs"]
pub mod appearance;
#[path = "../../shared/keys.rs"]
pub mod keys;
#[path = "../../shared/chrome"]
mod chrome {
    pub mod alert;
    pub mod emphasis;
    pub mod header;
    pub mod look;
    pub mod readonly;
    pub mod status;
    pub mod tag;
    pub mod text;
}
