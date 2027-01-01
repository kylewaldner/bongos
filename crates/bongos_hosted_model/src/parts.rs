//! A part of the hosted engine that is either on, carrying its value, or off, carrying the
//! [`Gate`] that turned it off.

use std::fmt;

/// Why a part is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gate {
    /// The pools setting is disabled.
    PoolsOff,
    /// The supervision setting is disabled.
    SupervisionOff,
    /// No executable path is known.
    NoExecutable,
    /// No sweep directory is known.
    NoSweepDir,
    /// No profile source is installed.
    NoProfiles,
    /// The queues cannot be reached.
    QueuesUnreachable,
}

impl fmt::Display for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Gate::PoolsOff => "pools are off",
            Gate::SupervisionOff => "supervision is off",
            Gate::NoExecutable => "no executable",
            Gate::NoSweepDir => "no sweep directory",
            Gate::NoProfiles => "no profiles",
            Gate::QueuesUnreachable => "queues are unreachable",
        })
    }
}

/// A part that is on with its value, or off with the gate that closed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gated<T> {
    On(T),
    Off(Gate),
}

impl<T> Gated<T> {
    pub fn is_on(&self) -> bool {
        matches!(self, Gated::On(_))
    }

    /// The value when the part is on.
    pub fn on(self) -> Option<T> {
        match self {
            Gated::On(value) => Some(value),
            Gated::Off(_) => None,
        }
    }

    /// The gate when the part is off.
    pub fn gate(&self) -> Option<Gate> {
        match self {
            Gated::On(_) => None,
            Gated::Off(gate) => Some(*gate),
        }
    }
}
