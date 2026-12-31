//! The views of the graph: `graph: show edits`, `repository: show trees`, `graph: dump` and the
//! `graph: rebalance` action with its palette filter. The engine, `bongos_graph`, knows none of
//! them; it serves the `graph` host command the rebalance action sends. Callers outside the
//! engine name the views here, not through `bongos_graph`.

pub mod edits_view;
pub mod graph_dump;
pub mod rebalance_action;
pub mod repos_chip;
pub mod repository;
pub mod trees_view;

pub use rebalance_action::{Rebalance, init_palette, register};

use gpui::App;

/// Registers what the views need of the engine: the `repos` row chip. Call after
/// `Part::Graph` started by `engine_parts::init` ([`bongos_graph::init`]).
pub fn init(cx: &mut App) {
    repos_chip::install(cx);
    init_palette(cx);
}

#[cfg(test)]
mod edits_view_tests;
#[cfg(test)]
mod graph_dump_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod repos_chip_tests;
#[cfg(test)]
mod trees_view_tests;
