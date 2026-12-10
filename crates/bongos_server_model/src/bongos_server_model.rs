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
    CONNECT_DEADLINE, Claim, Clock, InstanceGuard, Presence, RealClock, claim, probe,
};
#[cfg(unix)]
pub use location::{InstanceLocation, LocationInputs, MAX_SOCKET_PATH_BYTES};
pub use wire::{QuitChoice, QuitSummary, WaitOutcome};
