pub mod actions;
pub mod anim;
pub mod attach_view;
pub(crate) mod diagram;
pub mod diff_view;
pub mod drive;
pub mod docs;
pub mod expr;
#[cfg(target_os = "macos")]
mod hold_scroll;
pub mod inspect;
pub mod motion;
pub mod patch;
mod preview_images;
pub mod questions_view;
pub mod quote_view;
pub mod region;
pub mod render;
pub mod style;
#[cfg(target_os = "macos")]
mod system_usage;
pub mod thumbs;
pub mod trace_view;
pub mod widgets;
