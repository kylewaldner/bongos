//! The definitions check over a checkout on disk. This crate reads the `definitions/` folder of a
//! checkout once, read-only, and hands the bytes to the pure checks of
//! `bongos_definitions_check_model`. It executes nothing and uses no network.

mod load;
mod machine;
mod pass;
mod rules;

pub use load::{LOAD_RULE, LoadError, load_checkout, load_problem};
pub use machine::MachineFacts;
pub use pass::{WORKFLOW_RULE, check};
pub use rules::{CONTRIBUTORS, rule_set};

#[cfg(test)]
mod git_load_tests;
#[cfg(test)]
mod pass_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod pins_tests;
#[cfg(test)]
mod read_count_tests;
#[cfg(test)]
mod test_trees;
#[cfg(test)]
mod tests;
