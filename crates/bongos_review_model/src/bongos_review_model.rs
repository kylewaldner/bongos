//! The model of review mode: pull request references and the ref names that may reach a git
//! refspec ([`key`]), the pull request data read from GitHub ([`types`]) and the clock that
//! ages and timestamps read ([`clock`]). Pure data and functions; no UI, no processes and no
//! file access.

pub mod clock;
pub mod key;
pub mod types;

pub use clock::{Clock, FakeClock, SystemClock};
pub use key::{ACCEPTED_FORMS, PrKey, PrRefError, RefName, RefNameError, parse_pr_ref};
pub use types::{
    Checks, ChecksState, Comment, FileStatus, PrFile, PrState, PullRequest, Side, StackEntry,
    Thread, ThreadState, Verdict,
};

#[cfg(test)]
mod clock_tests;
#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod types_tests;
