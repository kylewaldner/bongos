//! The rebalancer: what a change leaves undone in the graph ([`analyze`]), the proposal an agent
//! writes to fix it, checked ([`verify`]) and applied purely ([`apply_proposal`], [`plan_split`])
//! within a [`Bound`], and the text of the result ([`report`]). The settings come from the
//! `[rebalance]` table of `project.toml` ([`RebalanceSettings`]). Nothing here writes a file,
//! takes a lock or stores a rank, a critical path or a ready set.

mod analyze;
mod proposal;
mod report;
mod settings;

pub use analyze::{Analysis, Conflict, Need, Numbers, Oversized, TagCount, analyze};
pub use proposal::{
    AppliedSplit, Bound, ChildrenPart, ExemptRule, LaneRules, PinRule, Proposal, ProposalApplied,
    ProposalCtx, ProposalRefusal, ProposedAreas, ProposedEdge, ProposedSize, ProposedSplit,
    SplitPart, TodosPart, apply_proposal, plan_split, verify,
};
pub use report::report;
pub use settings::{RebalanceSettings, SettingsRefusal, TABLE};
