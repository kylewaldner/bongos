//! Edits to a process environment, applied in order to a base environment.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One change to an environment. `Set` replaces a variable, `Unset` removes it and `PrependPath`
/// puts directories before the current `PATH`. `SetSecret` sets a variable from a secret: its
/// value lives in memory only, so a written record keeps the name and reads back without the
/// value, and applying such an edit changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnvEdit {
    Set {
        name: String,
        value: String,
    },
    Unset {
        name: String,
    },
    PrependPath {
        dirs: Vec<PathBuf>,
    },
    SetSecret {
        name: String,
        #[serde(skip)]
        value: SecretEnvValue,
    },
}

impl EnvEdit {
    /// A `SetSecret` edit holding `value`.
    pub fn secret(name: String, value: String) -> Self {
        EnvEdit::SetSecret {
            name,
            value: SecretEnvValue(Some(value)),
        }
    }
}

/// The in-memory value of a secret variable. It is never serialized and its `Debug` hides it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretEnvValue(Option<String>);

impl SecretEnvValue {
    /// The value, `None` once the edit was read back from a record.
    pub fn get(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl std::fmt::Debug for SecretEnvValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Some(_) => "<secret>",
            None => "<none>",
        })
    }
}
