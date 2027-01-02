//! The hosted engine: the `github` host command and read mode (the router), and `github branch`,
//! one branch of a fan-out spread over hosted jobs. It reads the lanes crate's hosted code through
//! `bongos_lanes::github_host` and `bongos_lanes::hosted_support`.

mod branch;
mod router;

use gpui::App;

/// Registers the host command and the read mode `github`.
pub fn init(cx: &mut App) {
    router::register(cx);
}
