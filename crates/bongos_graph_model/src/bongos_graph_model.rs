//! Graph edits: the operations a workflow node returns in a `graph_edits` output field
//! ([`ops`]), the scope a workflow declares for them ([`scope`]), and their pure application to a
//! project's parsed definitions ([`apply`]), which yields the definition changes to land or the
//! reason the batch is refused. A group's children planned in one go become one batch through
//! [`group_children`]. Which runs land their edits at their end is [`run_end`]. The
//! rebalancer's analysis, proposals and report are in [`rebalance`]. Nothing here touches git,
//! the state store, a process or the clock.

pub mod apply;
pub mod group_children;
pub mod ops;
pub mod rebalance;
pub mod repos;
pub mod run_end;
pub mod scope;

pub use apply::{Applied, ApplyCtx, EditRefusal, StartedFacts, apply};
pub use ops::{BatchError, EdgeKind, GraphEditBatch, GraphOp, NewTodo, TaskRef, validate_batch};
pub use run_end::{REBALANCE_VERIFY, lands_at_end};

#[cfg(test)]
mod apply_tests;
#[cfg(test)]
mod group_children_tests;
#[cfg(test)]
mod ops_tests;
#[cfg(test)]
mod rebalance_tests;
#[cfg(test)]
mod repos_tests;
#[cfg(test)]
mod run_end_tests;
#[cfg(test)]
mod test_support;
