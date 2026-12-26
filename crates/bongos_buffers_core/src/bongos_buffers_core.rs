//! Core of the buffer system above the pure model: the mode registry, the live buffer registry
//! and the surfaces it holds.

pub mod activity;
pub mod live;
pub mod modes;
pub mod quit;
pub mod settings;
pub mod surface;

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod surface_tests;

use gpui::App;

/// Installs the mode registry, keeping the modes crates initialized earlier registered, and the
/// live buffer registry with its hide hook, surface hooks and hidden dirty items hook.
pub fn init(cx: &mut App) {
    cx.default_global::<modes::ModeRegistry>();
    live::init(cx);
    surface::init(cx);
}
