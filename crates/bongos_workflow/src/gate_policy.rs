//! Gates that are not asked: a gate of a workflow node that a `[[gates]]` rule of the project's
//! verified definitions matches opens and closes in one write, closed by [`BY_POLICY`] with the
//! rule in its comment, and the run goes on without asking anyone.
//!
//! The rules are read when the gate opens, from the project's verified definitions as they are
//! then, not from the commit the run's definition was read at: a rule withdrawn while a run is live
//! asks at its next gate. A rule matches on the workflow's name, the run's layer, the attempt's
//! definition hash, the node, and when it names one the task's repository. A failed read asks.
//! Only a node's own gate is matched by a rule: a built-in's start gate opens by another path and
//! always asks, and the engine's run-end gates are settled without asking only by the project's
//! unattended approvals ([`run_end_close`]), which an `ask` rule naming the gate overrides. The whole of it is off while `github_lanes.enabled` is off, and then
//! every gate asks as before.

#[cfg(any(test, feature = "test-support"))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

pub use bongos_project_repo_model::GateRule;
pub use bongos_workflow_model::record::BY_POLICY;

use bongos_project_repo::StateHandle;
use bongos_workflow_model::FailureReason;

use crate::project_sources::RunProjects;
use crate::task_link::{DEPLOY_GATE, MERGE_GATE, REFUSED_GATE, TODO_GATE};

/// What a run's gate is matched on besides its node, as the run's record has it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateFacts {
    /// The workflow's name.
    pub workflow: String,
    /// The layer the definition came from: `shipped`, `profile` or `project`.
    pub layer: String,
    /// The definition hash of the run's current attempt.
    pub definition_hash: String,
    /// The task's repository (its primary); `None` when the run has none.
    pub repository: Option<String>,
}

/// The rules of a run's project as its verified definitions hold them now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateRules {
    /// `github_lanes.enabled` is off: every gate asks.
    Off,
    /// The `[[gates]]` rules, in file order; empty when the project declares none.
    Read(Vec<GateRule>),
    /// The verified definitions could not be read, with why: every gate asks.
    Unread(String),
}

/// Where the runtime reads the rules of a run's project at the moment one of its gates opens.
pub trait GateRuleSource: Send {
    fn rules(&self, run: &str) -> GateRules;

    /// The master commit the run's project has unattended approvals switched on at, now; `None`
    /// while the setting is off or the run's project is not known.
    fn unattended(&self, _run: &str) -> Option<String> {
        None
    }
}

/// The reason a decision of an unattended close gives: the setting.
pub const UNATTENDED_REASON: &str = "approvals.unattended is on";

/// How a gate closes without asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateClose {
    /// The gate's comment: the matching rule, or the unattended line.
    pub comment: String,
    /// Whether the project's unattended approvals closed it (and not a rule).
    pub unattended: bool,
}

/// Whether `rule` matches the gate of `node` in a run with `facts`. A rule that says to ask never
/// matches, and neither does one whose hash is not the run's.
pub fn matches(rule: &GateRule, facts: &GateFacts, node: &str) -> bool {
    !rule.ask && names_gate(rule, facts, node)
}

/// Whether `rule` is about the gate of `node` in a run with `facts`, whatever it says to do.
fn names_gate(rule: &GateRule, facts: &GateFacts, node: &str) -> bool {
    !rule.workflow.is_empty()
        && rule.workflow == facts.workflow
        && !rule.layer.is_empty()
        && rule.layer == facts.layer
        && !rule.hash.is_empty()
        && rule.hash == facts.definition_hash
        && !rule.node.is_empty()
        && rule.node == node
        && rule
            .repository
            .as_ref()
            .is_none_or(|repository| facts.repository.as_ref() == Some(repository))
}

/// The rule as a gate's comment says it.
pub fn describe(rule: &GateRule) -> String {
    let mut text = format!(
        "[[gates]] workflow = {}, layer = {}, node = {}, hash = {}",
        rule.workflow, rule.layer, rule.node, rule.hash
    );
    if let Some(repository) = &rule.repository {
        text.push_str(&format!(", repository = {repository}"));
    }
    text
}

/// How the gate of `node` closes: the first rule that matches, described, else (with the run's
/// project switched on at `unattended`, a master commit) the unattended line. `None` (ask) while the
/// feature is off, when the rules could not be read, or when nothing closes it; a rule that says to
/// ask asks even with unattended approvals on.
pub fn closing_rule(
    rules: &GateRules,
    facts: &GateFacts,
    node: &str,
    unattended: Option<&str>,
) -> Option<GateClose> {
    match rules {
        GateRules::Off => None,
        GateRules::Unread(why) => {
            log::warn!("workflows: the gate of {node} asks: the gate rules were not read: {why}");
            None
        }
        GateRules::Read(rules) => {
            if let Some(rule) = rules.iter().find(|rule| matches(rule, facts, node)) {
                return Some(GateClose {
                    comment: describe(rule),
                    unattended: false,
                });
            }
            let asked = rules.iter().any(|rule| names_gate(rule, facts, node));
            match unattended {
                Some(commit) if !asked => Some(GateClose {
                    comment: bongos_project_repo_model::hosted_approvals::unattended_line(commit),
                    unattended: true,
                }),
                _ => None,
            }
        }
    }
}

/// The reason a run ends with when its `@deploy` gate would open under unattended approvals.
pub const DEPLOY_NOT_CONFIRMED: &str = "deploy not confirmed";

/// What one of the engine's run-end gates ([`crate::task_link`]) does instead of asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEndClose {
    /// `@merge` or `@todo`: it opens and closes by policy.
    Close(GateClose),
    /// `@refused` or `@deploy`: it does not open; the run ends failed with this reason and text.
    /// Closing `@refused` would loop (a completion approved by it is refused again), and closing
    /// `@deploy` would confirm a deploy nothing showed.
    Fail(FailureReason, String),
}

/// How the run-end gate `gate` with `question` is settled without asking: only with the run's
/// project switched on at `unattended`, and only when [`closing_rule`] would close it (the rules
/// were read and no `ask` rule names it). `None` asks, as on main.
pub fn run_end_close(
    rules: &GateRules,
    facts: &GateFacts,
    gate: &str,
    question: &str,
    unattended: Option<&str>,
) -> Option<RunEndClose> {
    unattended?;
    let close = closing_rule(rules, facts, gate, unattended)?;
    match gate {
        MERGE_GATE | TODO_GATE => Some(RunEndClose::Close(close)),
        REFUSED_GATE => Some(RunEndClose::Fail(
            FailureReason::UnfinishedWork,
            question.to_string(),
        )),
        DEPLOY_GATE => Some(RunEndClose::Fail(
            FailureReason::ClaimNotVerified,
            DEPLOY_NOT_CONFIRMED.to_string(),
        )),
        _ => None,
    }
}

/// The app's source: the rules of the run's project from the verified definitions this process's
/// state writer holds, while `github_lanes.enabled` is on ([`VerifiedGateRules::set_enabled`]).
pub struct VerifiedGateRules {
    projects: RunProjects,
    enabled: Arc<AtomicBool>,
    unattended: UnattendedProjects,
}

/// Project id to the master commit its unattended approvals are switched on at; a project is
/// present only while its setting is on and its approvals are deferred.
pub(crate) type UnattendedProjects =
    Arc<std::sync::Mutex<std::collections::BTreeMap<String, String>>>;

impl VerifiedGateRules {
    /// Off until [`Self::set_enabled`].
    pub(crate) fn new(projects: RunProjects) -> Self {
        Self {
            projects,
            enabled: Arc::default(),
            unattended: Arc::default(),
        }
    }

    /// The map the engine sets projects' unattended approvals in.
    pub(crate) fn unattended_projects(&self) -> UnattendedProjects {
        self.unattended.clone()
    }

    /// The flag the engine sets from `github_lanes.enabled` at every tick.
    pub(crate) fn enabled(&self) -> Arc<AtomicBool> {
        self.enabled.clone()
    }
}

impl GateRuleSource for VerifiedGateRules {
    fn unattended(&self, run: &str) -> Option<String> {
        let id = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .map(|repo| repo.location().id.clone())?;
        self.unattended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned()
    }

    fn rules(&self, run: &str) -> GateRules {
        if !self.enabled.load(Ordering::SeqCst) {
            return GateRules::Off;
        }
        let repo = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned();
        let Some(repo) = repo else {
            return GateRules::Unread(format!("the project of run {run} is not known"));
        };
        let Some(writer) = repo.state().and_then(StateHandle::opened_writer) else {
            return GateRules::Unread(
                "the project's verified definitions are not held by this process".to_string(),
            );
        };
        match &writer.definitions().project {
            Some(project) => GateRules::Read(bongos_project_repo_model::gate_rules(project)),
            None => GateRules::Unread(
                "the verified definitions hold no readable project.toml".to_string(),
            ),
        }
    }
}

/// A source for tests: its answer is set from outside, and it can be changed while runs are live.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
pub struct FixedGateRules(pub Arc<Mutex<GateRules>>, pub Arc<Mutex<Option<String>>>);

#[cfg(any(test, feature = "test-support"))]
impl FixedGateRules {
    pub fn new(rules: GateRules) -> Self {
        Self(Arc::new(Mutex::new(rules)), Arc::default())
    }

    /// Switches unattended approvals on at `commit` (or off) for every run.
    pub fn set_unattended(&self, commit: Option<&str>) {
        *self.1.lock().unwrap_or_else(PoisonError::into_inner) = commit.map(str::to_string);
    }

    pub fn set(&self, rules: GateRules) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = rules;
    }
}

#[cfg(any(test, feature = "test-support"))]
impl GateRuleSource for FixedGateRules {
    fn unattended(&self, _run: &str) -> Option<String> {
        self.1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn rules(&self, _run: &str) -> GateRules {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
