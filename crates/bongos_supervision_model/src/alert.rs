//! The alert line a watcher pass finally produces: one JSON line per wake.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::snapshot::Timestamp;
use crate::watchers::{Severity, Target, To};

pub const ALERT_SCHEMA: &str = "watch-alert 1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertLine {
    pub schema: String,
    pub seq: u64,
    pub at: Timestamp,
    pub watcher: String,
    pub kind: Severity,
    pub key: String,
    pub target: Target,
    pub severity: Severity,
    pub to: To,
    pub text: String,
    pub late: bool,
    pub again: bool,
    /// The watcher host already showed this line to the person (a desktop notification), so the
    /// router records it as delivered. Absent in older lines, and left out when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notified: bool,
}

impl AlertLine {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<AlertLine, String> {
        let line: AlertLine = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if line.schema != ALERT_SCHEMA {
            return Err(format!("unknown schema `{}`", line.schema));
        }
        Ok(line)
    }
}

/// Repeat bookkeeping kept in the watcher state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeatState {
    pub seq: u64,
    pub last_woke: BTreeMap<String, Timestamp>,
}
