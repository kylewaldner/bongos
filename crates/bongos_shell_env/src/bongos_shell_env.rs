//! The shell environment: the PATH and variables of the user's login shell, and the state that
//! says whether they are known yet.
//!
//! The crate holds the settings ([`ShellEnvSettings`]), the pure merge of the environment bongos
//! was started with and the one the login shell prints ([`merge`], [`diff`]), the observable
//! state ([`ShellEnvironment`]), the two seams the service builds on ([`CaptureDriver`],
//! [`EnvSink`]) and the service itself ([`init`]).

mod merge;
mod process_env;
mod service;
mod settings;
mod state;

pub use merge::{EnvChange, EnvMap, PER_SHELL, StartEnv, diff, merge};
pub use process_env::ProcessEnv;
#[cfg(any(test, feature = "test-support"))]
pub use process_env::RecordingEnv;
pub use service::{CAPTURE_TIMEOUT, LoginShellDriver, ServiceHooks, init, init_with, passwd_shell};
pub use settings::ShellEnvSettings;
pub use state::{
    CaptureDriver, EnvSink, EnvStatus, ShellEnvEvent, ShellEnvState, ShellEnvironment,
};
pub use util::shell_env::CaptureFailure;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod service_tests;
