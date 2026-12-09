//! What the ledger knows of how each tier did on each step kind: the input of model routing's
//! `pass_rate_below` rules and of its cost comparisons ([`routing::History`]).
//!
//! The ledger's step rows name the node a try ran, not the step kind the workflow declared for it,
//! so the first-try results are kept per (workflow, node, tier) in [`TryStats`] and folded into a
//! [`History`] by the step kinds of the workflow at hand.

use std::collections::BTreeMap;

use bongos_workflow_model::StepKind;

use crate::ledger::{JobRow, StepKind as LedgerStepKind, StepOutcome, StepRow};
use crate::routing::History;

/// What the agent tries of one node on one tier came to.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Tally {
    /// First tries that passed or failed (a wait is no verdict).
    first_tries: u32,
    first_passed: u32,
    /// Every agent try, and what they cost together.
    tries: u32,
    cost_usd: f64,
}

/// The agent tries of the ledger, by workflow, node and tier.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TryStats {
    by_node: BTreeMap<(String, String, String), Tally>,
}

/// The first-try results and costs of the agent steps in `steps`, each under the workflow of its
/// job in `jobs` (a step of a run with no job row is left out; so is a step with no tier, which
/// ran with no routing).
pub fn try_stats(jobs: &[JobRow], steps: &[StepRow]) -> TryStats {
    let workflows: BTreeMap<&str, &str> = jobs
        .iter()
        .map(|job| (job.run.as_str(), job.workflow.as_str()))
        .collect();
    let mut stats = TryStats::default();
    for step in steps {
        if step.kind != LedgerStepKind::Agent {
            continue;
        }
        let (Some(workflow), Some(tier)) = (workflows.get(step.run.as_str()), &step.tier) else {
            continue;
        };
        let tally = stats
            .by_node
            .entry((workflow.to_string(), step.node.clone(), tier.clone()))
            .or_default();
        tally.tries += 1;
        tally.cost_usd += step.cost_usd;
        if step.try_number == 1 && step.outcome != StepOutcome::Waiting {
            tally.first_tries += 1;
            if step.outcome == StepOutcome::Succeeded {
                tally.first_passed += 1;
            }
        }
    }
    stats
}

impl TryStats {
    /// The history of the tiers for the step kinds of workflow `workflow`, whose nodes with a
    /// declared step kind are `nodes`: the share of first tries that passed and the mean cost of a
    /// try, per tier and step kind that has any tries.
    pub fn history(&self, workflow: &str, nodes: &[(String, StepKind)]) -> History {
        let mut sums: BTreeMap<(String, &'static str), Tally> = BTreeMap::new();
        for ((flow, node, tier), tally) in &self.by_node {
            if flow != workflow {
                continue;
            }
            for (name, kind) in nodes {
                if name != node {
                    continue;
                }
                let sum = sums.entry((tier.clone(), kind.as_str())).or_default();
                sum.first_tries += tally.first_tries;
                sum.first_passed += tally.first_passed;
                sum.tries += tally.tries;
                sum.cost_usd += tally.cost_usd;
            }
        }
        let mut history = History::default();
        for ((tier, kind), sum) in sums {
            if sum.first_tries > 0 {
                history.set(
                    &tier,
                    kind,
                    f64::from(sum.first_passed) / f64::from(sum.first_tries),
                );
            }
            if sum.tries > 0 {
                history.set_cost(&tier, kind, sum.cost_usd / f64::from(sum.tries));
            }
        }
        history
    }

    pub fn is_empty(&self) -> bool {
        self.by_node.is_empty()
    }
}
