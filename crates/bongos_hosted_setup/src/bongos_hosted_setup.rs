//! The window-independent half of `github: switch` and `github: set up`: the one-key change of a
//! switch and the git writes that land the generated files.

pub mod git_writes;
pub mod switch;

#[cfg(test)]
mod git_writes_tests;
#[cfg(test)]
mod switch_tests;
