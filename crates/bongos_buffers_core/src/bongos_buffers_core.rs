//! Core of the buffer system above the pure model: the mode registry, the live buffer registry
//! and the surfaces it holds.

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

/// Installs the empty mode registry and the live buffer registry, whose hide hook and surface
/// hooks follow the `buffers.enabled` setting, and its hidden dirty items hook, which stays.
pub fn init(cx: &mut App) {
    cx.set_global(modes::ModeRegistry::default());
    live::init(cx);
    surface::init(cx);
}
