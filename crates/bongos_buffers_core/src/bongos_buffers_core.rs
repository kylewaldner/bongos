//! Core of the buffer system above the pure model: the mode registry and the live buffer
//! registry.

pub mod live;
pub mod modes;
pub mod settings;

#[cfg(test)]
mod live_tests;

use gpui::App;

/// Installs the empty mode registry and the live buffer registry, whose hide hook follows the
/// `buffers.enabled` setting.
pub fn init(cx: &mut App) {
    cx.set_global(modes::ModeRegistry::default());
    live::init(cx);
}
