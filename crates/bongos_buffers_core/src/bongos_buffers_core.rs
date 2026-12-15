//! Core of the buffer system above the pure model: the mode registry.

pub mod modes;

use gpui::App;

/// Installs the empty mode registry.
pub fn init(cx: &mut App) {
    cx.set_global(modes::ModeRegistry::default());
}
