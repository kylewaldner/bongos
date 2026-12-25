use std::ffi::OsStr;

/// The environment variable that can request attach.
pub const ATTACH_ENV: &str = "BONGOS_AGENT_ATTACH";

/// Whether the environment variable is honored. Off: only the command line flag turns attach on.
pub const ATTACH_ENV_ON: bool = false;

/// True only when the value is exactly `1`.
pub fn env_value_is_on(env: Option<&OsStr>) -> bool {
    env.is_some_and(|value| value.as_encoded_bytes() == b"1")
}

/// Whether attach was requested by the flag or, when honored, the environment variable.
pub fn attach_requested(flag: bool, env: Option<&OsStr>) -> bool {
    flag || (ATTACH_ENV_ON && env_value_is_on(env))
}

/// Whether this process offers itself to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachMode {
    Off,
    On,
}

impl AttachMode {
    pub fn from_requested(requested: bool) -> Self {
        if requested { Self::On } else { Self::Off }
    }
}
