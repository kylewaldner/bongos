use serde::{Deserialize, Serialize};

/// Identifies one buffer for the life of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BufferId(u64);

impl BufferId {
    /// Wraps a raw number.
    pub fn new(n: u64) -> Self {
        Self(n)
    }

    /// The raw number.
    pub fn get(self) -> u64 {
        self.0
    }
}
