//! The flags each find in files history entry was run with. The history ring holds the input;
//! the flags are kept beside it in the `navigation_find_flags` namespace of the key-value
//! store, keyed by the input, for as many inputs as the ring keeps.

use bongos_navigation_model::flags::Flags;
use db::kvp::KeyValueStore;
use gpui::App;

use crate::quick::history;

/// The scoped namespace of the key-value store that holds the flags.
pub const NAMESPACE: &str = "navigation_find_flags";

/// The flags `input` was run with, if they were kept.
pub fn read(kvp: &KeyValueStore, input: &str) -> Option<Flags> {
    history::read_in(kvp, NAMESPACE, input)
}

/// Keeps `flags` for `input` in the background, and forgets the flags of the input the ring of
/// [`bongos_minibuffer_model::HISTORY_CAPACITY`] inputs drops for it.
pub fn write(kvp: &KeyValueStore, input: &str, flags: &Flags, cx: &App) {
    if let Some(task) = history::write_in(kvp, NAMESPACE, input, flags, cx) {
        task.detach();
    }
}
