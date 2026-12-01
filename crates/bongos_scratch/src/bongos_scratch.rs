//! Scratch notes for bongos: the `scratch` settings and the `scratch` and `scratch_list`
//! actions. Everything is behind `scratch.enabled`, which is off by default; while it is off the
//! commands are hidden from the palette and only echo that scratch notes are off.

mod actions;
mod settings;

use gpui::App;

pub use actions::{
    NOT_AVAILABLE_MESSAGE, OFF_MESSAGE, action_types, init_palette, register, scratch, scratch_list,
};
pub use settings::{MAX_AUTOSAVE_DELAY, MIN_AUTOSAVE_DELAY, ScratchSettings, clamp_autosave_delay};

/// Registers the settings and declares the prefix argument meaning of each action.
pub fn init(cx: &mut App) {
    use ::settings::Settings as _;
    ScratchSettings::register(cx);
    actions::declare_prefix_meanings(cx);
}

#[cfg(test)]
mod scratch_tests;
