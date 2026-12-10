//! Plain data types for diagram suggestions: the wire schema, requests, candidates and status.

use anyhow::{Context as _, Result};
use bongos_diagram_model::CodeBinding;
use serde::{Deserialize, Serialize};

/// The most proposals a reply keeps; extra ones are dropped.
pub const MAX_PROPOSALS: usize = 3;

/// One change to a diagram that a suggestion proposes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SuggestOp {
    /// Add a box next to an existing one.
    AddBox {
        /// Id of the box the new one hangs off.
        anchor: String,
        /// Title of the new box.
        title: String,
        /// Kind of the new box.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// Label of the edge from the anchor to the new box.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edge_label: Option<String>,
        /// Code symbol the new box is bound to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<CandidateRef>,
    },
    /// Add an edge between two existing boxes.
    AddEdge {
        /// Id of the box the edge starts at.
        from: String,
        /// Id of the box the edge ends at.
        to: String,
        /// Label of the edge.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Style of the edge.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style: Option<String>,
    },
    /// Change the kind of an existing box.
    SetKind {
        /// Id of the box.
        id: String,
        /// The new kind.
        kind: String,
    },
}

/// A proposed change with the reason for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    /// The change.
    pub op: SuggestOp,
    /// Why the change is proposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// A code symbol that a box could be bound to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateRef {
    /// Title to show for the symbol.
    pub title: String,
    /// The code the symbol lives in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<CodeBinding>,
    /// Label for an edge to the symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Where a list of candidates came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateOrigin {
    /// The language server's call hierarchy.
    CallHierarchy,
    /// The language server's references.
    References,
    /// The diagram alone; no language server answered.
    ModelOnly,
}

/// Candidates for the next box and where they came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candidates {
    /// Where the items came from.
    pub origin: CandidateOrigin,
    /// The candidates.
    pub items: Vec<CandidateRef>,
}

/// A request for suggestions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuggestRequest {
    /// The prompt to send.
    pub prompt: String,
    /// Model to use; `None` takes the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The view that asks. A backend keeps at most one waiting request per view, the newest;
    /// requests with no view share one slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<u64>,
}

/// The reply to a suggestion request: `{ "proposals": [...] }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuggestReply {
    /// The proposals, at most [`MAX_PROPOSALS`].
    pub proposals: Vec<Proposal>,
}

impl SuggestReply {
    /// Parses a reply, rejecting anything but the schema, and keeps at most [`MAX_PROPOSALS`].
    pub fn from_json(text: &str) -> Result<SuggestReply> {
        let mut reply: SuggestReply =
            serde_json::from_str(text).context("suggestion reply does not match the schema")?;
        reply.proposals.truncate(MAX_PROPOSALS);
        Ok(reply)
    }
}

/// What the project says about the task being worked on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectContext {
    /// The goal of the current task.
    pub task_goal: Option<String>,
    /// Headings of the task's plan.
    pub plan_headings: Vec<String>,
    /// Names of the project's modules.
    pub module_names: Vec<String>,
    /// Titles of the project's diagrams.
    pub diagram_titles: Vec<String>,
}

/// A title offered while typing a box title.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TitleCandidate {
    /// The title.
    pub title: String,
    /// Extra text to show beside it.
    pub detail: Option<String>,
}

/// What the suggestion machinery is doing, for the status line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SuggestStatus {
    /// A request is in flight.
    pub fetching: bool,
    /// Where the latest candidates came from.
    pub origin: Option<CandidateOrigin>,
    /// Suggestions are paused.
    pub paused: bool,
    /// Requests made so far.
    pub calls: u32,
    /// Most requests allowed.
    pub call_cap: u32,
    /// Money spent so far, in US dollars.
    pub spend_usd: f64,
    /// The user is not logged in to the service.
    pub login_missing: bool,
    /// Why suggestions cannot be fetched (no program, logged out, the process kept failing), for
    /// the status line; `None` while they can.
    pub note: Option<String>,
}

#[cfg(test)]
#[path = "types_tests.rs"]
mod tests;
