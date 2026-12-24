//! The places the merged environment goes: the environment of this process, and a recording one
//! for tests.

use std::sync::Mutex;

use crate::{
    merge::{EnvChange, EnvMap},
    state::EnvSink,
};

/// Serializes every change this crate makes to the process environment, and the reads of it.
static PROCESS_ENV_LOCK: Mutex<()> = Mutex::new(());

/// The environment of this process. It is the only sink that changes it.
pub struct ProcessEnv;

impl EnvSink for ProcessEnv {
    fn apply(&self, changes: &[EnvChange]) {
        let _guard = PROCESS_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for change in changes {
            match change {
                // SAFETY: changing the environment races any thread reading it at the same time.
                // Every change this crate makes goes through this lock, and the service applies
                // the merged environment from the main thread before the spawns that wait for
                // the shell environment read it.
                EnvChange::Set { key, value } => unsafe { std::env::set_var(key, value) },
                // SAFETY: as for `set_var` above.
                EnvChange::Remove { key } => unsafe { std::env::remove_var(key) },
            }
        }
    }

    fn current(&self) -> EnvMap {
        let _guard = PROCESS_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect()
    }
}

/// A sink that keeps its variables in a map and records every batch of changes applied to it.
#[cfg(any(test, feature = "test-support"))]
pub struct RecordingEnv {
    current: Mutex<EnvMap>,
    applied: Mutex<Vec<Vec<EnvChange>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl RecordingEnv {
    /// A sink whose variables start as `vars`.
    pub fn new(vars: EnvMap) -> Self {
        Self {
            current: Mutex::new(vars),
            applied: Mutex::new(Vec::new()),
        }
    }

    /// Every batch of changes applied so far, in order.
    pub fn applied(&self) -> Vec<Vec<EnvChange>> {
        self.applied
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl EnvSink for RecordingEnv {
    fn apply(&self, changes: &[EnvChange]) {
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for change in changes {
            match change {
                EnvChange::Set { key, value } => {
                    current.insert(key.clone(), value.clone());
                }
                EnvChange::Remove { key } => {
                    current.remove(key);
                }
            }
        }
        self.applied
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(changes.to_vec());
    }

    fn current(&self) -> EnvMap {
        self.current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}
