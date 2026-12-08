//! The real [`HealStart`]: starts a run of the shipped `heal` workflow on the failure a heal was
//! admitted for. The run is a project run started by the healer, in a working copy made for it,
//! with the tiers and pass limits the effective healing bounds give.
//!
//! Everything it touches is a seam ([`HealEngine`], [`HealWorkingCopies`], [`HealRouting`],
//! [`HealProject`], [`HealFailures`]) so it needs no engine and no repository to be tested.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_supervision_model::bounds::EffectiveHeal;
use bongos_supervision_model::heal::ActiveHeal;
use bongos_unattended_model::routing::RoutingTable;
use bongos_work_model::Author;
use bongos_workflow::{RunTree, StartRequest};
use bongos_workflow_model::{InputValue, NodeTier, PassLimit, UnattendedChoice, record::StartedBy};

use crate::heal_coordinator::{Coordinator, Outcome};
use crate::heal_seams::{HealBoundsSource, HealStart};

/// The shipped workflow a heal runs.
pub const HEAL_WORKFLOW: &str = "heal";
/// The workflow input that carries the failure.
pub const FAILURE_INPUT: &str = "failure";

/// Starts a workflow run (the engine, on its own thread).
pub trait HealEngine: Send + Sync {
    /// Starts `request` in `project`; the id of the run.
    fn start(&self, project: &str, request: StartRequest) -> Result<String, String>;
}

/// Makes the working copy a heal works in.
pub trait HealWorkingCopies: Send + Sync {
    /// A working copy called `name` of `project`, authored by `author`; its path.
    fn create(&self, project: &str, name: &str, author: &Author) -> Result<PathBuf, String>;
}

/// The project's routing table and what its runners can do.
pub trait HealRouting: Send + Sync {
    /// The routing table; `None` when the project has none (nodes run on their own model).
    fn table(&self, project: &str) -> Option<RoutingTable>;
    /// Whether `runner` can enforce workflow policy (a runner with no hook cannot).
    fn runner_enforces_policy(&self, project: &str, runner: &str) -> bool;
}

/// What a heal takes from the project.
pub trait HealProject: Send + Sync {
    /// Whether the project runs unattended, and who decided it.
    fn unattended(&self, project: &str) -> UnattendedChoice;
    /// The app's `unattended.max_fix_rounds`, when it is known.
    fn max_fix_rounds(&self, project: &str) -> Option<u32>;
}

/// The failure a heal is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealFailure {
    /// The failure as the triage node reads it.
    pub text: String,
    /// The failed node is a program node.
    pub program_node: bool,
}

/// Looks up the failure of the run a heal was admitted for.
pub trait HealFailures: Send + Sync {
    fn failure(&self, project: &str, heal: &ActiveHeal) -> HealFailure;
}

/// Why a heal does not start, before anything is made.
fn refusal(tier: &str) -> String {
    format!("heal tier {tier} is not in the routing table")
}

/// The seams of a [`HealRunStarter`].
#[derive(Clone)]
pub struct HealRunSeams {
    pub engine: Arc<dyn HealEngine>,
    pub copies: Arc<dyn HealWorkingCopies>,
    pub routing: Arc<dyn HealRouting>,
    pub project: Arc<dyn HealProject>,
    pub failures: Arc<dyn HealFailures>,
    pub bounds: Arc<dyn HealBoundsSource>,
}

/// The [`HealStart`] that starts the `heal` workflow.
pub struct HealRunStarter {
    seams: HealRunSeams,
}

impl HealRunStarter {
    pub fn new(seams: HealRunSeams) -> Self {
        Self { seams }
    }

    /// The tiers of the three nodes, or the refusal. `None` tiers when there is no table.
    fn node_tiers(
        &self,
        project: &str,
        effective: &EffectiveHeal,
        program_node: bool,
    ) -> Result<Vec<NodeTier>, String> {
        let Some(table) = self.seams.routing.table(project) else {
            return Ok(Vec::new());
        };
        let triage = &effective.triage_tier.value;
        let fix = &effective.fix_tier.value;
        let review = &effective.review_tier.value;
        let position = |name: &str| table.tiers.iter().position(|tier| tier.name == name);
        let triage_at = position(triage).ok_or_else(|| refusal(triage))?;
        position(fix).ok_or_else(|| refusal(fix))?;
        position(review).ok_or_else(|| refusal(review))?;
        let last = table
            .settings
            .ceiling
            .as_deref()
            .and_then(position)
            .unwrap_or(table.tiers.len() - 1);
        let triage_at = if program_node {
            (triage_at + 1).min(last.max(triage_at))
        } else {
            triage_at
        };
        let triage = table.tiers[triage_at].name.clone();
        for name in [&triage, fix, review] {
            let tier = &table.tiers[position(name).expect("declared")];
            if !self
                .seams
                .routing
                .runner_enforces_policy(project, &tier.runner)
            {
                return Err(format!(
                    "heal tier {name}: its runner cannot enforce workflow policy"
                ));
            }
        }
        Ok(vec![
            NodeTier {
                node: "triage".into(),
                tier: triage,
            },
            NodeTier {
                node: "fix".into(),
                tier: fix.clone(),
            },
            NodeTier {
                node: "review".into(),
                tier: review.clone(),
            },
        ])
    }

    fn pass_limits(
        &self,
        project: &str,
        effective: &EffectiveHeal,
        unattended: bool,
    ) -> Vec<PassLimit> {
        let mut fix_rounds = effective.fix_rounds.value;
        let mut review_rounds = effective.review_rounds.value;
        if unattended && let Some(cap) = self.seams.project.max_fix_rounds(project) {
            fix_rounds = fix_rounds.min(cap);
            review_rounds = review_rounds.min(cap);
        }
        vec![
            PassLimit {
                from: "check".into(),
                to: "fix".into(),
                max: fix_rounds,
            },
            PassLimit {
                from: "review".into(),
                to: "fix".into(),
                max: review_rounds,
            },
        ]
    }

    /// The request that starts the heal, with its working copy made. Refused before anything is
    /// made when a tier is not usable.
    pub fn request(&self, project: &str, heal: &ActiveHeal) -> Result<StartRequest, String> {
        let effective = self.seams.bounds.effective(project, &heal.workflow);
        let failure = self.seams.failures.failure(project, heal);
        let node_tiers = self.node_tiers(project, &effective, failure.program_node)?;
        let unattended = self.seams.project.unattended(project);
        let pass_limits = self.pass_limits(project, &effective, unattended.value);
        let mut author = Author::healer("healer");
        author.run = Some(heal.run.clone());
        let path = self.seams.copies.create(project, &heal.heal_id, &author)?;
        let mut request = StartRequest::project(project);
        request.workflow = Some(HEAL_WORKFLOW.to_string());
        request.overrides =
            BTreeMap::from([(FAILURE_INPUT.to_string(), InputValue::Text(failure.text))]);
        request.started_by = StartedBy::Healer;
        request.tree = RunTree::Existing { path };
        request.unattended = Some(unattended);
        request.pass_limits = pass_limits;
        request.node_tiers = node_tiers;
        Ok(request)
    }

    /// A heal run ended: tells the coordinator, after `fix_landed` when its fix change landed.
    pub fn run_ended(
        coordinator: &Coordinator,
        heal_id: &str,
        fix_landed: bool,
    ) -> Result<Option<Outcome>, String> {
        if fix_landed {
            coordinator.fix_landed(heal_id)?;
        }
        coordinator.heal_ended(heal_id)
    }
}

impl HealStart for HealRunStarter {
    fn start(&self, project: &str, heal: &ActiveHeal) -> Result<(), String> {
        let request = self.request(project, heal)?;
        self.seams.engine.start(project, request).map(|_| ())
    }
}
