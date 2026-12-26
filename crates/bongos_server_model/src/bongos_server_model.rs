//! The types behind the long-lived bongos instance: where it lives on disk, what its command line
//! client and the instance say to each other, and the files that start it at login.

#[cfg(unix)]
pub mod instance;
#[cfg(unix)]
pub mod location;
pub mod login_files;
pub mod wire;

#[cfg(unix)]
pub use instance::{
    CONNECT_DEADLINE, Claim, Clock, InstanceGuard, Presence, RealClock, claim, holder_pid, probe,
};
#[cfg(unix)]
pub use location::{InstanceLocation, LocationInputs, MAX_SOCKET_PATH_BYTES};
pub use wire::{QuitChoice, QuitSummary, WaitOutcome};

/// The environment variable naming a data directory when `--user-data-dir` is not given.
pub const DATA_DIR_ENV: &str = "BONGOS_DATA_DIR";

/// `$BONGOS_DATA_DIR`, when set to a non-empty UTF-8 value.
pub fn env_data_dir() -> Option<String> {
    std::env::var(DATA_DIR_ENV)
        .ok()
        .filter(|dir| !dir.is_empty())
}

/// The data directory this process runs with: the `--user-data-dir` flag, which wins, or
/// `$BONGOS_DATA_DIR`. The app's data directory and the instance location both follow it, so a
/// launch with the variable set and one with the same directory as a flag share one instance.
pub fn data_dir_override(flag: Option<&str>) -> Option<String> {
    pick_data_dir(flag, env_data_dir)
}

fn pick_data_dir(flag: Option<&str>, env: impl FnOnce() -> Option<String>) -> Option<String> {
    flag.map(str::to_string).or_else(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_flag_beats_env() {
        let env = || Some("/env".to_string());
        assert_eq!(pick_data_dir(Some("/flag"), env).as_deref(), Some("/flag"));
        assert_eq!(pick_data_dir(None, env).as_deref(), Some("/env"));
        assert_eq!(pick_data_dir(None, || None), None);
    }
}
