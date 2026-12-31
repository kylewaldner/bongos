//! The views of unattended runs: the `wait`, `decision`, routing, throughput and progress report
//! commands, the Ledger view, and the window halves of wait keeping and of the inbox bridge. The
//! engine, `bongos_unattended`, knows none of them; [`init`] registers what they need against it.

pub mod decision_command;
pub mod inbox_bridge_window;
pub mod ledger_view;
pub mod progress_report;
pub mod routing_command;
pub mod throughput_command;
pub mod wait_command;
pub mod wait_keeping_window;

use gpui::App;

pub use decision_command::{DECISION_NAMESPACE, DecisionCommand};
pub use ledger_view::{LedgerSource, LedgerView, LedgerViewCommand, StoreLedger, show_ledger_view};
pub use progress_report::ProgressReport;
pub use wait_command::{ProbeNow, action_types, init_palette, register};

/// Registers the views' side of unattended runs: the toast that tells a person about a wait, the
/// actions of the items the inbox bridge posts, and the prefix arguments of the throughput and
/// progress reports. Call after `Part::Unattended` started by
/// `engine_parts::init` ([`bongos_unattended::init`]).
pub fn init(cx: &mut App) {
    bongos_unattended::wait_keeping::set_notifier(wait_keeping_window::notify, cx);
    inbox_bridge_window::register_actions(cx);
    throughput_command::declare_prefix(cx);
    progress_report::declare_prefix(cx);
    init_palette(cx);
}

#[cfg(test)]
mod ledger_view_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod palette_tests;
