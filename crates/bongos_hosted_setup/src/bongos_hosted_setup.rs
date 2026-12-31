//! The window-independent half of `github: switch` and `github: set up`: the one-key change of a
//! switch, the git writes that land the generated files, and the headless plan and apply of set
//! up, regenerate and switch, with the proof of a person a person's command acquires for a plan.

pub mod apply;
pub mod git_writes;
pub mod person;
pub mod plan;
pub mod session;
pub mod set_up;
pub mod switch;
pub mod switch_mode;
pub mod verify;

#[cfg(test)]
mod apply_golden_tests;
#[cfg(test)]
mod apply_tests;
#[cfg(test)]
mod git_writes_tests;
#[cfg(test)]
mod person_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod scenario_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod set_up_tests;
#[cfg(test)]
mod switch_mode_tests;
#[cfg(test)]
mod switch_tests;
#[cfg(test)]
mod verify_tests;

pub use plan::init;
