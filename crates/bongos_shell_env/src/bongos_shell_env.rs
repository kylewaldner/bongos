//! The shell environment: the PATH and variables of the user's login shell, and the state that
//! says whether they are known yet.
//!
//! This crate holds the contract only: the settings ([`ShellEnvSettings`]), the pure merge of the
//! environment bongos was started with and the one the login shell prints ([`merge`], [`diff`]),
//! the observable state ([`ShellEnvironment`]) and the two seams a service builds on
//! ([`CaptureDriver`], [`EnvSink`]).

mod merge;
mod settings;
mod state;

pub use merge::{EnvChange, EnvMap, PER_SHELL, StartEnv, diff, merge};
pub use settings::ShellEnvSettings;
pub use state::{
    CaptureDriver, EnvSink, EnvStatus, ShellEnvEvent, ShellEnvState, ShellEnvironment,
};
pub use util::shell_env::CaptureFailure;

#[cfg(test)]
mod tests;
