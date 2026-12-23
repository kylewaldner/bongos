//! The window-independent half of `github: switch` and `github: set up`: the one-key change of a
//! switch, the git writes that land the generated files, and the headless plan and apply of set
//! up, regenerate and switch.

pub mod apply;
pub mod git_writes;
pub mod plan;
pub mod switch;
pub mod switch_mode;

#[cfg(test)]
mod apply_tests;
#[cfg(test)]
mod git_writes_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod switch_mode_tests;
#[cfg(test)]
mod switch_tests;

pub use plan::init;
