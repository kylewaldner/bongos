//! The macOS Notification Center sink. Only `user_info_url` is compiled on
//! other platforms.

#[cfg(target_os = "macos")]
mod center;
#[cfg(target_os = "macos")]
mod delegate;
#[cfg(target_os = "macos")]
mod macos_sink;
mod user_info;

#[cfg(target_os = "macos")]
pub use macos_sink::{ClickCallback, MacosSink};
pub use user_info::user_info_url;
