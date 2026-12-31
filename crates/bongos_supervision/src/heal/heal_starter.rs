//! The heal starter: starts a run of the shipped `heal` workflow on the failure a heal was
//! admitted for. The run is a project run started by the healer, in a working copy made for it,
//! with the tiers and pass limits the effective healing bounds give.
//!
//! Everything it touches goes through the two ports ([`ProjectPort`], [`EnginePort`]) so it needs
//! no engine and no repository to be tested.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_supervision_model::bounds::EffectiveHeal;
use bongos_supervision_model::brief::{BRIEF_FILE, build as build_brief};
use bongos_supervision_model::heal::ActiveHeal;
use bongos_supervision_model::heal_run::{RAISED_REVIEW_NODE, REVIEW_NODE};
use bongos_work_model::Author;
use bongos_workflow::{RunTree, StartRequest};
use bongos_workflow_model::{InputValue, NodeTier, PassLimit, record::StartedBy};

use crate::core::ports::{EnginePort, ProjectPort};
use crate::heal::heal_notes::{HealLearning, notes_file};

/// The shipped workflow a heal runs.
pub(crate) const HEAL_WORKFLOW: &str = "heal";
/// The workflow input that carries the failure.
pub(crate) const FAILURE_INPUT: &str = "failure";
/// The workflow input that carries the brief ([`BRIEF_FILE`]).
pub(crate) const BRIEF_INPUT: &str = "brief";
/// The folder of the project's workflow definitions, under `definitions/`.
pub(crate) const WORKFLOWS_DIR: &str = "workflows";

/// What the coordinator's seams still take of the engine (it moves onto [`EnginePort`] in a
/// later change).
pub(crate) trait HealEngine: Send + Sync {
    /// Starts `request` in `project`; the id of the run.
    fn start(&self, project: &str, request: StartRequest) -> Result<String, String>;
    /// Cancels the heal run `run` with `reason`. Cancelling a run that has ended is not an error.
    fn cancel(&self, project: &str, run: &str, reason: &str) -> Result<(), String>;
    /// Retries the failed node of `run` at `key` (`fresh_session` starts it without the session
    /// of the failed try).
    fn retry(&self, project: &str, run: &str, key: &str, fresh_session: bool)
    -> Result<(), String>;
    /// Revises the person's last answer of `run` at `key` with `comment`.
    fn revise(&self, project: &str, run: &str, key: &str, comment: &str) -> Result<(), String>;
    /// What the ledger records the run `run` cost, in US dollars.
    fn cost_usd(&self, project: &str, run: &str) -> f64;
}

/// What the coordinator's seams still take of the working copies (they move onto
/// [`ProjectPort`] in a later change).
pub(crate) trait HealWorkingCopies: Send + Sync {
    /// A working copy called `name` of `project`, authored by `author`; its path.
    fn create(&self, project: &str, name: &str, author: &Author) -> Result<PathBuf, String>;
    /// Abandons the working copy `name` of `project`: its changes are dropped. A copy that is
    /// gone already (abandoned before) fails with an error that starts with
    /// [`crate::heal::heal_recovery::NO_WORKING_COPY`]. The production adapter maps the repository's
    /// answers to that: `ProjectRepo`'s abandon returns `Ok` for a change already `Abandoned`
    /// (done, `Ok` here too) and `AbandonRefused::Unknown` for a change or working copy it does
    /// not know, which must become an error starting with `NO_WORKING_COPY`, never another
    /// error, or a restart retries the abandon of a missing copy forever.
    fn abandon(&self, project: &str, name: &str) -> Result<(), String>;
    /// Writes `file` (`heal-brief.md`, say) into the files of the heal run made for the copy
    /// `name`; the file is the run's, never part of the working copy's changes.
    fn put_run_file(&self, project: &str, name: &str, file: &str, text: &str)
    -> Result<(), String>;
}

pub(crate) use crate::core::ports::HealFailure;

/// Copies the definition folder `from` into `workflows/<folder name>/` of the working copy
/// `copy`, as a project override, unless the project already has that folder. The folder
/// copied, or `None` when the project already overrides it.
pub(crate) fn copy_as_override(from: &Path, copy: &Path) -> Result<Option<PathBuf>, String> {
    let name = from
        .file_name()
        .ok_or_else(|| format!("{} names no definition folder", from.display()))?;
    let to = copy.join(DEFINITIONS_DIR).join(WORKFLOWS_DIR).join(name);
    if to.exists() {
        return Ok(None);
    }
    copy_dir(from, &to)
        .map_err(|error| format!("copying {} into the working copy: {error}", from.display()))?;
    Ok(Some(to))
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The bounds of the two loops back into `fix`: `check -> fix` is `fix_rounds`, each review's
/// `-> fix` is `review_rounds`, both lowered to `cap` (`unattended.max_fix_rounds` in an
/// unattended heal) so the heal escalates through its own bound before the unattended stop list
/// would block it.
pub(crate) fn pass_limits(fix_rounds: u32, review_rounds: u32, cap: Option<u32>) -> Vec<PassLimit> {
    let (fix_rounds, review_rounds) = match cap {
        Some(cap) => (fix_rounds.min(cap), review_rounds.min(cap)),
        None => (fix_rounds, review_rounds),
    };
    let limit = |from: &str, max: u32| PassLimit {
        from: from.into(),
        to: "fix".into(),
        max,
    };
    vec![
        limit("check", fix_rounds),
        limit(REVIEW_NODE, review_rounds),
        limit(RAISED_REVIEW_NODE, review_rounds),
    ]
}

/// Why a heal does not start, before anything is made.
fn refusal(tier: &str) -> String {
    format!("heal tier {tier} is not in the routing table")
}

/// The ports of a [`HealRunStarter`].
#[derive(Clone)]
pub(crate) struct HealRunSeams {
    pub project: Arc<dyn ProjectPort>,
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "the coordinator's start goes through the engine port; only the tests start through here"
        )
    )]
    pub engine: Arc<dyn EnginePort>,
}

/// Starts the `heal` workflow.
pub(crate) struct HealRunStarter {
    seams: HealRunSeams,
    learning: Option<Arc<dyn HealLearning>>,
}

impl HealRunStarter {
    pub fn new(seams: HealRunSeams) -> Self {
        Self {
            seams,
            learning: None,
        }
    }

    /// The brief holds the notes as master has them now (a person's landed edit included).
    pub fn with_learning(mut self, learning: Arc<dyn HealLearning>) -> Self {
        self.learning = Some(learning);
        self
    }

    /// The tiers of the three nodes, or the refusal. `None` tiers when there is no table.
    fn node_tiers(
        &self,
        project: &str,
        effective: &EffectiveHeal,
        program_node: bool,
    ) -> Result<Vec<NodeTier>, String> {
        let Some(table) = self.seams.project.routing_table(project) else {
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
        let review_at = position(review).expect("declared");
        let raised = table.tiers[(review_at + 1).min(last.max(review_at))]
            .name
            .clone();
        for name in [&triage, fix, review, &raised] {
            let tier = &table.tiers[position(name).expect("declared")];
            if !self
                .seams
                .project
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
                node: REVIEW_NODE.into(),
                tier: review.clone(),
            },
            NodeTier {
                node: RAISED_REVIEW_NODE.into(),
                tier: raised,
            },
        ])
    }

    fn pass_limits(
        &self,
        project: &str,
        effective: &EffectiveHeal,
        unattended: bool,
    ) -> Vec<PassLimit> {
        let cap = if unattended {
            self.seams.project.max_fix_rounds(project)
        } else {
            None
        };
        pass_limits(
            effective.fix_rounds.value,
            effective.review_rounds.value,
            cap,
        )
    }

    /// The text of `heal-brief.md` of `heal`.
    pub fn brief(&self, project: &str, heal: &ActiveHeal) -> String {
        let mut input = self.seams.project.brief_input(project, heal);
        input.class_by_person = heal.edit_by.clone();
        input.recurring = heal.recurring;
        input.overrun = crate::heal::heal_overrun::overrun_brief(heal);
        if let Some(learning) = &self.learning {
            let effective = self.seams.project.effective_heal(project, &heal.workflow);
            let path = notes_file(&effective, &heal.workflow);
            match learning.master_notes(project, &path) {
                Ok(text) => input.notes = text.unwrap_or_default(),
                Err(error) => log::error!(
                    "supervision: reading the notes {path} from master for {}: {error}",
                    heal.heal_id
                ),
            }
        }
        build_brief(input)
    }

    /// The request that starts the heal, with its working copy made. Refused before anything is
    /// made when a tier is not usable.
    pub fn request(&self, project: &str, heal: &ActiveHeal) -> Result<StartRequest, String> {
        let effective = self.seams.project.effective_heal(project, &heal.workflow);
        let failure = self.seams.project.failure(project, heal);
        let node_tiers = self.node_tiers(project, &effective, failure.program_node)?;
        let unattended = self.seams.project.unattended(project);
        let pass_limits = self.pass_limits(project, &effective, unattended.value);
        let mut author = Author::healer("healer");
        author.run = Some(heal.run.clone());
        let path = self
            .seams
            .project
            .create_copy(project, &heal.heal_id, &author)?;
        if let Some(from) = &failure.override_from {
            copy_as_override(from, &path)?;
        }
        let brief = self.brief(project, heal);
        self.seams
            .project
            .put_run_file(project, &heal.heal_id, BRIEF_FILE, &brief)?;
        let mut request = StartRequest::project(project);
        request.workflow = Some(HEAL_WORKFLOW.to_string());
        request.overrides = BTreeMap::from([
            (FAILURE_INPUT.to_string(), InputValue::Text(failure.text)),
            (BRIEF_INPUT.to_string(), InputValue::Text(brief)),
        ]);
        request.started_by = StartedBy::Healer;
        request.tree = RunTree::Existing { path };
        request.unattended = Some(unattended);
        request.pass_limits = pass_limits;
        request.node_tiers = node_tiers;
        Ok(request)
    }
}

#[cfg(test)]
impl HealRunStarter {
    /// Starts the heal run of `heal` through the engine port.
    pub fn start(
        &self,
        project: &str,
        heal: &ActiveHeal,
    ) -> Result<(), crate::core::heal_error::HealError> {
        use crate::core::heal_error::HealError;
        let request = self
            .request(project, heal)
            .map_err(HealError::StartRefused)?;
        self.seams
            .engine
            .start(project, request)
            .map(|_| ())
            .map_err(|error| HealError::StartRefused(error.to_string()))
    }
}
