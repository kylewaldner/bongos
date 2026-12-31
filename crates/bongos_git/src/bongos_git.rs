//! The one layer every `git` and `gh` process of bongos runs through. [`GitCommand`] builds a git
//! command over a named [`EnvPolicy`], so no inherited variable points git at another repository,
//! index or configuration, and runs it with its input written while its output is read.
//! [`run_blocking`] runs one of its futures to completion off the main thread. [`GhCommand`] does
//! the same for the GitHub command-line tool, over a [`GhPolicy`] and [`Credentials`], and
//! [`gh::classify`] names what a failed `gh` run says.

pub mod command;
pub mod env;
pub mod gh;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

pub use command::{GitCommand, GitError, run_blocking};
pub use env::EnvPolicy;
pub use gh::{Credentials, GhClass, GhClasses, GhCommand, GhFailure, GhPolicy, GhRunError};

#[cfg(test)]
mod command_tests;
#[cfg(test)]
mod env_tests;
