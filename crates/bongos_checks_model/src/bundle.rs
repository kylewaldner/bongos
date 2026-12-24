//! The evidence bundle: what a branch brings back from a check run on another host. The result
//! its step reported, its records, the tail of each record's output, and the rate-history
//! entries the branch appended, written as one TOML file. [`EvidenceBundle::fit`] makes the bundle fit a size
//! limit by cutting output tails only, so a record, its verdict, failing list and flaky outcome,
//! and every history entry always arrive whole.

use serde::{Deserialize, Serialize};

use crate::evidence::EvidenceRecord;

/// The schema version a bundle is written with.
pub const BUNDLE_SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceBundle {
    pub schema: u32,
    /// What the branch's step reported, as JSON text, so the side that adopts the records
    /// reports the same; never cut by [`EvidenceBundle::fit`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default)]
    pub records: Vec<EvidenceRecord>,
    #[serde(default)]
    pub outputs: Vec<BundleOutput>,
    /// The rate-history entries the branch appended, in the order it appended them.
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

/// The tail of one record's output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleOutput {
    /// The id of the record the output belongs to.
    pub record: String,
    /// The last bytes of the output.
    pub tail: String,
    /// Bytes cut from the start of the tail to make the bundle fit.
    #[serde(default)]
    pub truncated_bytes: u64,
}

/// One rate-history entry: a test signature and whether that run flaked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub signature: String,
    pub flaked: bool,
}

/// What [`EvidenceBundle::fit`] did.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// The bundle fits the limit.
    Fits,
    /// Every tail is cut and the bundle is still `bytes` long, over the limit.
    TooLarge { bytes: usize },
}

impl Default for EvidenceBundle {
    fn default() -> Self {
        Self {
            schema: BUNDLE_SCHEMA,
            result: None,
            records: Vec::new(),
            outputs: Vec::new(),
            history: Vec::new(),
        }
    }
}

impl EvidenceBundle {
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// Cuts output tails, oldest record first (record ids order by time), from the start of
    /// each tail and on character boundaries, until the serialized bundle is at most
    /// `limit_bytes` long. Records and history entries are never touched. Each cut adds to the
    /// output's `truncated_bytes`.
    pub fn fit(&mut self, limit_bytes: usize) -> Result<Fit, toml::ser::Error> {
        let mut order: Vec<usize> = (0..self.outputs.len()).collect();
        order.sort_by(|a, b| self.outputs[*a].record.cmp(&self.outputs[*b].record));
        let mut size = self.to_toml()?.len();
        for index in order {
            while size > limit_bytes && !self.outputs[index].tail.is_empty() {
                let output = &mut self.outputs[index];
                let mut cut = (size - limit_bytes).min(output.tail.len());
                while !output.tail.is_char_boundary(cut) {
                    cut += 1;
                }
                output.tail.drain(..cut);
                output.truncated_bytes += cut as u64;
                size = self.to_toml()?.len();
            }
            if size <= limit_bytes {
                return Ok(Fit::Fits);
            }
        }
        Ok(if size <= limit_bytes {
            Fit::Fits
        } else {
            Fit::TooLarge { bytes: size }
        })
    }
}
