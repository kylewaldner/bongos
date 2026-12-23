//! The window-independent half of `github: switch` and `github: set up`: the one-key change of a
//! switch, the git writes that land the generated files, and the headless plan and apply of set
//! up and regenerate.

pub mod apply;
pub mod git_writes;
pub mod plan;
pub mod switch;

#[cfg(test)]
mod apply_tests;
#[cfg(test)]
mod git_writes_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod switch_tests;

pub use plan::init;
