//! The real [`HealStart`]: starts a run of the shipped `heal` workflow on the failure a heal was
//! admitted for. The run is a project run started by the healer, in a working copy made for it,
//! with the tiers and pass limits the effective healing bounds give.
//!
//! Everything it touches is a seam ([`HealEngine`], [`HealWorkingCopies`], [`HealRouting`],
//! [`HealProject`], [`HealFailures`]) so it needs no engine and no repository to be tested.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_supervision_model::bounds::EffectiveHeal;
use bongos_supervision_model::brief::{BRIEF_FILE, BriefInput, build as build_brief};
use bongos_supervision_model::heal::ActiveHeal;
use bongos_supervision_model::heal_run::{RAISED_REVIEW_NODE, REVIEW_NODE};
use bongos_unattended_model::routing::RoutingTable;
use bongos_work_model::Author;
use bongos_workflow::{RunTree, StartRequest};
use bongos_workflow_model::{InputValue, NodeTier, PassLimit, UnattendedChoice, record::StartedBy};

use crate::heal::heal_coordinator::{Coordinator, Outcome};
use crate::heal::heal_error::HealError;
use crate::heal::heal_notes::{HealLearning, notes_file};
use crate::heal::heal_seams::{HealBoundsSource, HealStart};

/// The shipped workflow a heal runs.
pub const HEAL_WORKFLOW: &str = "heal";
/// The workflow input that carries the failure.
pub const FAILURE_INPUT: &str = "failure";
/// The workflow input that carries the brief ([`BRIEF_FILE`]).
pub const BRIEF_INPUT: &str = "brief";
/// The folder of the project's workflow definitions, under `definitions/`.
pub const WORKFLOWS_DIR: &str = "workflows";

/// Starts a workflow run (the engine, on its own thread).
pub trait HealEngine: Send + Sync {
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

/// Makes the working copy a heal works in.
pub trait HealWorkingCopies: Send + Sync {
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
    /// The folder of the healed definition when it comes from the shipped or the user-level
    /// layer: the heal copies it into the working copy's `workflows/` first, so the fix edits a
    /// project override (the shipped and user-level files are never edited).
    pub override_from: Option<PathBuf>,
}

/// Copies the definition folder `from` into `workflows/<folder name>/` of the working copy
/// `copy`, as a project override, unless the project already has that folder. The folder
/// copied, or `None` when the project already overrides it.
pub fn copy_as_override(from: &Path, copy: &Path) -> Result<Option<PathBuf>, String> {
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

/// Looks up the failure of the run a heal was admitted for.
pub trait HealFailures: Send + Sync {
    fn failure(&self, project: &str, heal: &ActiveHeal) -> HealFailure;
}

/// What a heal's brief is made of, gathered from the project (the notes file on main, the heal
/// log, the failure record and the paths of the run's evidence, the watchers' last reports, the
/// waiting list and the recurrence).
pub trait HealBriefs: Send + Sync {
    fn input(&self, project: &str, heal: &ActiveHeal) -> BriefInput;
}

/// The bounds of the two loops back into `fix`: `check -> fix` is `fix_rounds`, each review's
/// `-> fix` is `review_rounds`, both lowered to `cap` (`unattended.max_fix_rounds` in an
/// unattended heal) so the heal escalates through its own bound before the unattended stop list
/// would block it.
pub fn pass_limits(fix_rounds: u32, review_rounds: u32, cap: Option<u32>) -> Vec<PassLimit> {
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

/// The seams of a [`HealRunStarter`].
#[derive(Clone)]
pub struct HealRunSeams {
    pub engine: Arc<dyn HealEngine>,
    pub copies: Arc<dyn HealWorkingCopies>,
    pub routing: Arc<dyn HealRouting>,
    pub project: Arc<dyn HealProject>,
    pub failures: Arc<dyn HealFailures>,
    pub briefs: Arc<dyn HealBriefs>,
    pub bounds: Arc<dyn HealBoundsSource>,
}

/// The [`HealStart`] that starts the `heal` workflow.
pub struct HealRunStarter {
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
        let review_at = position(review).expect("declared");
        let raised = table.tiers[(review_at + 1).min(last.max(review_at))]
            .name
            .clone();
        for name in [&triage, fix, review, &raised] {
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
        let mut input = self.seams.briefs.input(project, heal);
        input.class_by_person = heal.edit_by.clone();
        input.recurring = heal.recurring;
        input.overrun = crate::heal::heal_overrun::overrun_brief(heal);
        if let Some(learning) = &self.learning {
            let effective = self.seams.bounds.effective(project, &heal.workflow);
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
        let effective = self.seams.bounds.effective(project, &heal.workflow);
        let failure = self.seams.failures.failure(project, heal);
        let node_tiers = self.node_tiers(project, &effective, failure.program_node)?;
        let unattended = self.seams.project.unattended(project);
        let pass_limits = self.pass_limits(project, &effective, unattended.value);
        let mut author = Author::healer("healer");
        author.run = Some(heal.run.clone());
        let path = self.seams.copies.create(project, &heal.heal_id, &author)?;
        if let Some(from) = &failure.override_from {
            copy_as_override(from, &path)?;
        }
        let brief = self.brief(project, heal);
        self.seams
            .copies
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

    /// A heal run ended: tells the coordinator, after `fix_landed` when its fix change landed.
    pub fn run_ended(
        coordinator: &Coordinator,
        heal_id: &str,
        fix_landed: bool,
    ) -> Result<Option<Outcome>, String> {
        if fix_landed {
            coordinator.fix_landed(heal_id)?;
        }
        coordinator.heal_ended(heal_id).map_err(String::from)
    }
}

impl HealStart for HealRunStarter {
    fn start(&self, project: &str, heal: &ActiveHeal) -> Result<(), HealError> {
        let request = self
            .request(project, heal)
            .map_err(HealError::StartRefused)?;
        self.seams
            .engine
            .start(project, request)
            .map(|_| ())
            .map_err(HealError::StartRefused)
    }
}
