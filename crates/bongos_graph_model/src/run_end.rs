//! Which runs land their graph edits at their success end, as one change, instead of per step.

use bongos_workflow_model::Definition;
use bongos_workflow_model::definition::LandAt;
use bongos_workflow_model::record::{RunToml, StartedBy};

/// The built-in program a rebalancer's verify node uses: a definition with such a node lands its
/// edits at its end.
pub use bongos_workflow_model::validate::REBALANCE_VERIFY;

/// Whether the run of `def` recorded as `record` lands its graph edits when it reaches its
/// success end: its `[graph_edits]` says `land_at = "run-end"`, or it has a node using
/// [`REBALANCE_VERIFY`] and was not started by a landing check (which never lands from inside a
/// check). `started_by` is the engine's word, never a caller's.
pub fn lands_at_end(def: &Definition, record: &RunToml) -> bool {
    let declared = def
        .graph_edits
        .as_ref()
        .is_some_and(|decl| decl.land_at == LandAt::RunEnd);
    let rebalancer = def.nodes.iter().any(|node| {
        node.use_node
            .as_ref()
            .is_some_and(|name| name.value == REBALANCE_VERIFY)
    });
    declared || (rebalancer && record.started_by != StartedBy::Landing)
}
