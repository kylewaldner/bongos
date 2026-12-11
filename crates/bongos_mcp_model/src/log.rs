use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A source of the current time, so callers can inject one.
pub trait Clock {
    /// Milliseconds since the Unix epoch.
    fn now_millis(&self) -> i64;
}

/// The real clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_millis(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0)
    }
}

/// The session a call came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogSession {
    pub id: String,
    pub label: String,
    pub kind: String,
}

/// Marks on a logged call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogFlags {
    #[serde(rename = "override", default)]
    pub override_: bool,
    #[serde(default)]
    pub refused: bool,
}

/// One logged tool call. It never holds the session token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    /// Unix milliseconds.
    pub at: i64,
    pub session: LogSession,
    pub tool: Option<String>,
    pub arguments: Value,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub duration_ms: u64,
    pub flags: LogFlags,
}

impl LogEntry {
    /// The largest size, in bytes, a logged argument or result field may have.
    pub const MAX_FIELD_BYTES: usize = 64 * 1024;
}
