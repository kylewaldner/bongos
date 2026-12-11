//! Unattended runs model for bongos: the plain data and decisions of runs that carry on without a
//! person. This crate is plain Rust and does not depend on gpui.

pub mod decisions;
pub mod edit_match;
pub mod enforcement;
pub mod env;
pub mod history;
pub mod hook;
pub mod layers;
pub mod ledger;
pub mod node_policy;
pub mod policy;
pub mod prereq;
pub mod progress;
pub mod routing;
pub mod secrets;
pub mod stop_list;
pub mod throughput;
pub mod usage;
pub mod waiting;
pub mod waits;

#[cfg(test)]
mod decisions_tests;
#[cfg(test)]
mod edit_match_tests;
#[cfg(test)]
mod enforcement_tests;
#[cfg(test)]
mod env_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod hook_tests;
#[cfg(test)]
mod ledger_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod prereq_tests;
#[cfg(test)]
mod progress_tests;
#[cfg(test)]
mod routing_tests;
#[cfg(test)]
mod secrets_tests;
#[cfg(test)]
mod stop_list_tests;
#[cfg(test)]
mod throughput_tests;
#[cfg(test)]
mod usage_tests;
#[cfg(test)]
mod waiting_tests;
#[cfg(test)]
mod waits_tests;
