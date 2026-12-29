//! Diagrams: the box-and-edge picture of a codebase, shown in the editor. This crate holds the
//! settings and the actions; while `diagram.enabled` is false every action is hidden from the
//! command palette and only says that diagrams are off. Nothing is bound to a key here.

pub mod actions;
pub mod agent_api;
pub mod binding;
pub mod canvas;
pub mod chat_send;
pub mod focus;
pub mod freeform;
pub mod generate;
pub mod grid_index;
pub mod history;
pub mod layout_run;
pub mod minimap;
pub mod nav_input;
pub mod notes;
pub mod open;
pub mod paint;
pub mod palette_cmds;
pub mod proposals;
pub mod publish;
pub mod review_artifacts;
pub mod review_clicks;
pub mod review_mode;
pub mod search;
pub mod select;
mod settings;
pub mod store;
pub mod suggest;
pub mod text_cache;
pub mod view;
pub mod view_state;
pub mod watcher;
pub mod write_new;

pub use actions::{
    DiagramToast, action_types, freeform_action_types, init_palette, publish_action_types,
    register, review,
};
pub use settings::{DiagramSettings, DiagramSuggestionSettings};
pub use view::stale;

use bongos_emacs::prefix_arg::{Meaning, declare};
use gpui::App;

/// Starts diagrams: tells the prefix argument what each action does with it and starts each part.
pub fn init(cx: &mut App) {
    for name in actions::COUNTED {
        declare(cx, name, Meaning::CountField);
    }
    for name in actions::READS {
        declare(cx, name, Meaning::Reads);
    }
    for name in actions::IGNORED.iter().chain(actions::review::NAMES) {
        declare(cx, name, Meaning::Ignored);
    }
    for name in actions::FREEFORM_COUNTED {
        declare(cx, name, Meaning::CountField);
    }
    for name in actions::FREEFORM_IGNORED
        .iter()
        .chain(actions::publish::NAMES)
    {
        declare(cx, name, Meaning::Ignored);
    }
    register_parts(cx);
    init_palette(cx);
}

fn register_parts(cx: &mut App) {
    store::register(cx);
    view::register(cx);
    canvas::register(cx);
    nav_input::register(cx);
    open::register(cx);
    layout_run::register(cx);
    notes::register(cx);
    binding::register(cx);
    watcher::register(cx);
    agent_api::register(cx);
    generate::register(cx);
    chat_send::register(cx);
    review_mode::register(cx);
    review_artifacts::register(cx);
    minimap::register(cx);
    focus::register(cx);
    search::register(cx);
    proposals::register(cx);
    palette_cmds::register(cx);
    freeform::register(cx);
    suggest::init(cx);
}

#[cfg(test)]
mod palette_gate_tests;
