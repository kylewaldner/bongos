//! The `github` word of the command line, served by the process that holds a project's writer (the
//! host command `github`) and, with no writer, by the app's read mode of the same name.
//!
//! The answers are in `bongos_hosted::github_words`; this module loads what they read (the
//! project's definitions at the commit it shows) and asks the project's authority. Both entry
//! points refuse while `github_lanes.enabled` is off, and every verb refuses under local
//! authority before it reads anything.
//!
//! Three verbs only the writer serves, for `github job` and `github finish`: `give-back` (the
//! give-back of `bongos_hosted::finish`: the lane's work pushed, then its claim released with the
//! note of how the job ended, at the job's start, its end and the workflow's finish), `prepare` (the declared code repositories are
//! cloned or fetched, the project checkout gets its credential helper, and the engine-only
//! secrets are set from the hosted settings) and `preflight` (the runner preflight of the active
//! profile). The profile crate, which sits above this one, gives the engine-only secrets and the
//! preflight through [`on_hosted_settings`] and [`set_runner_preflight`].
//!
//! The writer also serves `branch`, for `github branch`: one branch of a fan-out spread over
//! hosted jobs ([`crate::github_branch`]).
//!
//! The writer also serves `verify-job`, for `github verify-job`: the runner checks of the verify
//! job (first the profile check [`set_runner_verify`] gives, whose install steps may install what
//! the others look for, then the sandbox, the agent CLI and each clone), then
//! [`bongos_hosted::verify_job::run_verify_job`], which reads the host's files and writes
//! `hosted/verify` last, by one swap.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_definitions_check_model::DefinitionFiles;
use bongos_engine_host::{HostCommands, HostHandler, ReadExit, ReadModes};
use bongos_forge::{CallOptions, Forge as _, GhForge, RepoRef};
use bongos_hosted::checkouts::{self, Repository};
use bongos_hosted::dispatch::{
    PassOptions, PassSeams, PassStore, PassWrite, Records, SeamInput, SeamReport, Stored, run_pass,
};
use bongos_hosted::evidence::{
    Begin as EvidenceBegin, EvidenceInput, EvidenceWriter, Outcome as EvidenceOutcome, Scrub,
    build as build_evidence, evidence_name,
};
use bongos_hosted::finish::{
    Caller, GiveBackRequest, GiveBackSeams, Held, JobOutcome, Release, parse_class,
};
use bongos_hosted::github_words::{AUTHORITY_REFUSAL, Loaded, Refusal, answer};
use bongos_hosted::health::{CedeWrite, HealthSeams, WriteError};
use bongos_hosted::progress::{
    Begin, Outcome, ProgressWriter, WriteResult, build as build_progress, cancel_name,
    cancel_requested,
};
use bongos_hosted::requirements::{PresenceOptions, repo_ref_of_url};
use bongos_hosted::triggers::{HostedTriggers, TriggerEffects, TriggerSweep};
use bongos_hosted::verify_job::{RunnerChecks, VerifyInput};
use bongos_hosted::watch::WatchSeams;
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::cache_paths::clone_keep_report;
use bongos_hosted_model::dispatch::{WorkClass, WorkItem};
use bongos_hosted_model::generate::{ACTIONS_API_ENV, DEFAULT_BRANCH_ENV, GITHUB_TOKEN_ENV};
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_hosted_model::plan::HostedPlan;
use bongos_lanes_model::Progress;
use bongos_project_profile_model::{Profile, parse_profile};
use bongos_project_repo::{
    GithubLanesSettings, PeerIdentity, ProjectRepo, SharedWrites, StateReader,
};
use bongos_project_repo_model::Problem;
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, LOCAL, Provenance, RecordKey, RecordKind, RetryPolicy,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_supervision_model::pass::Thresholds;
use bongos_supervision_model::watchers::Declaration;
use bongos_work_engine::pr_watch;
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_work_model::ProjectFile;
use bongos_workflow_model::FailureReason;
use gpui::{App, AppContext as _, Global, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::accept_graph::file_at;
use crate::definitions::{LANES_FILE, LANES_FOLDER};
use crate::read_modes::{location, read_only_repo};
use crate::remote_claims::{ClaimClass, ClaimNotes, RemoteAuthority};

/// The namespace of the host command and the name of the read mode.
pub const GITHUB_NAMESPACE: &str = "github";

/// What the word says while `github_lanes.enabled` is off.
pub const GITHUB_OFF: &str = "GitHub-hosted lanes are off (github_lanes.enabled)";

/// The file of the hosted settings, inside [`DEFINITIONS_DIR`].
const HOSTED_FILE: &str = "github/github.toml";

/// Serves the host command and the read mode `github`.
pub fn register(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(GITHUB_NAMESPACE, handler, cx);
    ReadModes::register_async(GITHUB_NAMESPACE, github_mode, cx);
}

/// The folder of `definitions/` that holds the hosted settings.
pub(crate) const HOSTED_FOLDER: &str = "github";

/// The problems of one file of the `github` folder (`path` relative to `definitions/`): the
/// hosted settings must parse and validate, each problem with its line. Other files are not read.
pub(crate) fn validate_hosted_folder(path: &std::path::Path, text: &str) -> Vec<Problem> {
    let shown = path.to_string_lossy().replace('\\', "/");
    if shown != HOSTED_FILE {
        return Vec::new();
    }
    match HostedSettings::parse(text) {
        Ok(_) => Vec::new(),
        Err(diagnostics) => diagnostics
            .iter()
            .map(|diagnostic| Problem {
                path: shown.clone(),
                reason: format!("line {}: {}", diagnostic.line, diagnostic.message),
            })
            .collect(),
    }
}

fn run_reporting(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.run_reporting)
}

fn is_enabled(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// Whether the project's shared writes are made in its own transaction (local authority). A
/// record that cannot be read counts as local: nothing hosted runs without a known authority.
///
/// A repository with no writer (the read mode) has no opened authority and cannot ask for the
/// writer's record, so its `[authority]` table is read from the project file at the commit it
/// shows.
pub async fn in_transaction(repo: &ProjectRepo) -> bool {
    if let Some(system) = repo.opened_authority() {
        return matches!(system.shared(), SharedWrites::InTransaction);
    }
    let Ok(commit) = repo.shown_commit().await.map(|shown| shown.0) else {
        return true;
    };
    match file_at(repo, &commit, &project_file_path()).await {
        Ok(Some(text)) => local_in_project_file(&text),
        _ => true,
    }
}

/// The project file's path in the repository.
fn project_file_path() -> String {
    format!("{DEFINITIONS_DIR}/{PROJECT_FILE}")
}

/// Whether the text of a project file names local authority; text that cannot be read counts as
/// local.
fn local_in_project_file(text: &str) -> bool {
    AuthorityRecord::parse_project_toml(text).map_or(true, |record| record.system == LOCAL)
}

#[cfg(test)]
mod tests {
    use super::{
        heal_answer_found, heal_in_flight, healing_answer, local_in_project_file, push_branches,
        set_healing_probe, validate_hosted_folder,
    };

    #[gpui::test]
    fn the_healing_probe_answers_no_until_one_is_set(cx: &mut gpui::TestAppContext) {
        let runs = vec!["run-1".to_string()];
        cx.update(|cx| {
            assert!(!heal_in_flight("p1", &runs, cx));
            set_healing_probe(
                std::rc::Rc::new(|project, runs, _| {
                    project == "p1" && runs.iter().any(|run| run == "run-1")
                }),
                cx,
            );
            assert!(heal_in_flight("p1", &runs, cx));
            assert!(!heal_in_flight("p2", &runs, cx));
            assert!(!heal_in_flight("p1", &["run-2".to_string()], cx));
        });
        // The driver reads the answer under the shared key.
        let answer = healing_answer(false);
        let message: serde_json::Value =
            serde_json::from_str(answer["message"].as_str().unwrap()).unwrap();
        assert_eq!(message[bongos_hosted::job::HEALING_KEY], false);
    }

    #[gpui::test]
    fn the_healing_answer_is_no_while_self_healing_is_off_even_with_a_probe_saying_yes(
        cx: &mut gpui::TestAppContext,
    ) {
        let runs = vec!["run-1".to_string()];
        cx.update(|cx| {
            set_healing_probe(std::rc::Rc::new(|_, _, _| true), cx);
            assert!(heal_answer_found(true, "p1", &runs, cx));
            assert!(!heal_answer_found(false, "p1", &runs, cx));
        });
    }

    #[test]
    fn the_hosted_settings_file_is_validated_with_its_lines() {
        let path = std::path::Path::new("github/github.toml");
        assert!(validate_hosted_folder(path, "schema = 1\n").is_empty());
        let problems = validate_hosted_folder(path, "schema = 1\nfrobnicate = 2\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].path, "github/github.toml");
        assert!(problems[0].reason.starts_with("line 2: "), "{problems:?}");
        let other = std::path::Path::new("github/notes.md");
        assert!(validate_hosted_folder(other, "anything").is_empty());
    }

    #[test]
    fn the_push_branches_are_those_the_push_triggers_watch() {
        let text = r#"schema = 1
[[trigger]]
name = "deploy"
on = { push = { repository = "app", branch = "main" } }
action = { workflow = "check" }

[[trigger]]
name = "again"
on = { push = { repository = "app", branch = "main" } }
action = { workflow = "check" }

[[trigger]]
name = "nightly"
on = { timer = { at = ["03:00"] } }
action = { workflow = "check" }
"#;
        let branches = push_branches(text);
        assert_eq!(branches.len(), 2);
        assert!(
            branches
                .iter()
                .all(|watched| watched.repository == "app" && watched.branch == "main")
        );
        assert!(push_branches("").is_empty());
        assert!(push_branches("= not toml").is_empty());
    }

    #[test]
    fn a_github_authority_table_is_not_local() {
        let text = "[authority]\nsystem = \"github\"\nhandoff = 1\n";
        assert!(!local_in_project_file(text));
    }

    #[test]
    fn local_missing_or_unreadable_authority_is_local() {
        assert!(local_in_project_file("[authority]\nsystem = \"local\"\n"));
        assert!(local_in_project_file("name = \"p\"\n"));
        assert!(local_in_project_file("[authority\nsystem = "));
        assert!(local_in_project_file("authority = 3\n"));
    }
}

/// Told the hosted settings of a project each time they are read and differ from the last read:
/// `None` when the project has no hosted settings file (or it cannot be read).
pub type HostedSettingsObserver = Rc<dyn Fn(Option<&HostedSettings>, &mut App)>;

/// Runs the runner preflight of the project with this id; an error is the text of the problems.
pub type RunnerPreflight = Rc<dyn Fn(&str, &mut App) -> Task<Result<(), String>>>;

/// Runs the profile check of the verify job for the project with this id: the profile's install
/// actions, then `profile verify --deep`. `Ok` says what passed, an error why it failed. It runs
/// before the job's sandbox and agent checks, so they see what the install actions installed.
pub type RunnerVerify = Rc<dyn Fn(&str, &mut App) -> Task<Result<String, String>>>;

/// What the trigger step of the dispatcher pass is built from: the project, its authority's
/// shared state, the triggers file at the commit the pass reads, and the declared code
/// repositories.
pub struct PassTriggersRequest {
    pub project: String,
    pub engine: EngineId,
    pub state: Arc<dyn bongos_project_repo::SharedState>,
    pub retry: RetryPolicy,
    /// The text of the triggers file ([`TRIGGERS_DEFINITIONS_FILE`]) at that commit; empty when
    /// there is none.
    pub triggers_text: String,
    /// The text of the queues file ([`QUEUES_DEFINITIONS_FILE`]) at that commit; empty when there
    /// is none.
    pub queues_text: String,
    /// The tasks of the graph at that commit, for the `task_done` and `all_done` conditions.
    pub tasks: Vec<bongos_pools_model::TaskFacts>,
    pub repositories: Vec<Repository>,
    /// The `[self_healing]` table and `approvals.unattended`, for the sink a failed trigger run of
    /// the pass's own is filed through.
    pub self_healing: bongos_hosted_model::SelfHealing,
    pub unattended_approvals: bool,
}

/// What the conditions of the triggers read of each task of `graph`: its work kind, its
/// ancestors and whether it is Done. The remote keeps no checks rows, so none is held by owed
/// checks.
pub fn task_facts(graph: &bongos_lanes_model::PickGraph) -> Vec<bongos_pools_model::TaskFacts> {
    let mut facts = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<(bongos_lanes_model::TaskId, Vec<String>)> = graph
        .top()
        .iter()
        .rev()
        .map(|id| (id.clone(), Vec::new()))
        .collect();
    while let Some((id, ancestors)) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(task) = graph.task(&id) else {
            continue;
        };
        let mut below = ancestors.clone();
        below.push(id.0.clone());
        for child in task.children.iter().rev() {
            stack.push((child.clone(), below.clone()));
        }
        facts.push(bongos_pools_model::TaskFacts {
            id: id.0.clone(),
            work_kind: task.work_kind.clone(),
            ancestors,
            state_done: task.state == bongos_lanes_model::TaskState::Done,
            checks_owed: false,
            checks_done: false,
        });
    }
    facts
}

/// The pass's trigger step: which triggers are due, and the remote writes of a firing. Both run
/// on the pass's own thread.
pub struct PassTriggers {
    pub sweep: Box<dyn TriggerSweep + Send>,
    pub effects: Box<dyn TriggerEffects + Send + Sync>,
}

/// Builds the trigger step of the dispatcher pass; `None` runs the pass with no trigger step.
pub type PassTriggersFactory = Rc<dyn Fn(PassTriggersRequest, &mut App) -> Option<PassTriggers>>;

/// What the dead-hold step of the dispatcher pass is built from: the project and the pools file
/// at the commit the pass reads.
pub struct PassHoldsRequest {
    pub project: String,
    /// The text of the pools file ([`POOLS_DEFINITIONS_FILE`]) at that commit; empty when there is
    /// none.
    pub pools_text: String,
}

/// The pass's dead-hold step: releases the pool holds of hosted jobs whose run is gone. It runs on
/// the pass's own thread, in the health step after the give-backs, over the pass's store.
pub trait PassHolds: Send {
    fn release(&mut self, store: &dyn PassStore, input: &SeamInput) -> SeamReport;
}

/// Builds the dead-hold step of the dispatcher pass; `None` runs the pass with no such step.
pub type PassHoldsFactory = Rc<dyn Fn(PassHoldsRequest, &mut App) -> Option<Box<dyn PassHolds>>>;

/// What the queue-item give-back of the dispatcher pass is built from: the pass's engine and
/// shared state, the project, its `[self_healing]` table and the queues file at the commit the
/// pass reads.
pub struct ItemGiveBackRequest {
    pub project: String,
    pub engine: EngineId,
    pub state: Arc<dyn bongos_project_repo::SharedState>,
    pub retry: RetryPolicy,
    pub self_healing: bongos_hosted_model::SelfHealing,
    /// The text of the queues file ([`QUEUES_DEFINITIONS_FILE`]) at that commit; empty when there
    /// is none.
    pub queues_text: String,
    /// The commit the pass read and the tree id of its definitions directory; `None` when
    /// unreadable.
    pub definitions: Option<bongos_hosted_model::DefinitionsAt>,
}

/// Gives back a queue item whose hosted run was lost: the health step's
/// [`HealthSeams::give_back_item`], over the queue records the pools crate owns. It runs on the
/// pass's own thread and blocks it.
pub trait ItemGiveBack: Send {
    /// Gives item `seq` of `queue` back after the run `run_id` of `holder` was lost (`why`), one
    /// try used; `Ok(false)` when it is no longer claimed by `holder` under `run_id`.
    fn give_back(
        &mut self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
    ) -> Result<bool, bongos_hosted::health::WriteError>;

    /// Sweeps the retry records at time `now`; the note lines it made. By default it does
    /// nothing.
    fn retry_sweep(&mut self, _now: u64) -> Result<Vec<String>, bongos_hosted::health::WriteError> {
        Ok(Vec::new())
    }
}

/// Builds the queue-item give-back of the dispatcher pass; `None` leaves the health step with no
/// queue to write, so it gives back no item.
pub type ItemGiveBackFactory =
    Rc<dyn Fn(ItemGiveBackRequest, &mut App) -> Option<Box<dyn ItemGiveBack>>>;

/// What the watchers step of the dispatcher pass judges with: the watcher declarations in force at
/// the commit the pass reads (or why they could not be read) and the thresholds they override.
pub struct PassWatchRules {
    pub declarations: Result<Vec<Declaration>, String>,
    pub thresholds: Thresholds,
}

/// Builds the watchers step's rules from the files under `watchers/` at the commit the pass reads
/// (text by path relative to `definitions/`), or why they could not be read; `None` runs the pass
/// with no watchers step.
pub type PassWatchFactory =
    Rc<dyn Fn(Result<BTreeMap<String, String>, String>, &mut App) -> Option<PassWatchRules>>;

/// The queues whose records the dispatcher pass reads for the links of their fixes, given the
/// lane table and the hosted kinds: the queues those kinds pull while `queues.links` is on, none
/// while it is off (then the pass reads no queue record and plans as it did without links); and,
/// given the `[self_healing]` table, the fix queue while self-healing is on, for the health step
/// to release the records its ended items hold.
pub type PassQueuesFactory = Rc<
    dyn Fn(
        &bongos_lanes_model::LaneTable,
        &[String],
        &bongos_hosted_model::SelfHealing,
        &mut App,
    ) -> PassQueueNames,
>;

/// The queues the dispatcher pass reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassQueueNames {
    /// The queues whose fixes' links the plan follows; empty while `queues.links` is off.
    pub links: Vec<String>,
    /// The fix queue, read for the health step while self-healing is on; `None` while it is off.
    pub fix: Option<String>,
    /// Whether `queues.fix_scope` is on.
    pub fix_scope: bool,
}

impl PassQueueNames {
    /// Every queue the pass reads, each once.
    pub fn read(&self) -> Vec<String> {
        let mut names = self.links.clone();
        if let Some(fix) = &self.fix
            && !names.contains(fix)
        {
            names.push(fix.clone());
        }
        names
    }
}

/// Builds the sink a stopped hosted run is filed through, for the project with id `project`
/// under its `[self_healing]` table (the pools crate, which sits above this one, owns the queues
/// the stops are filed in); `None` while self-healing is off or the queue cannot be reached, and
/// the caller then keeps today's behavior. The sink is `Send`: the give-back files through it on a
/// thread of its own.
pub type StopSinkFactory = Rc<
    dyn Fn(
        &str,
        &bongos_hosted_model::SelfHealing,
        bool,
        &mut App,
    ) -> Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
>;

/// Builds the bound on the heals of a stop, kept with the stop's fix-queue item, for the project
/// with id `project` under its `[self_healing]` table (the pools crate, which sits above this one,
/// owns the queues); `None` while the queues cannot be reached from this process. It is made
/// whether or not self-healing is on, so a heal claim begun before it was turned off still ends;
/// the heal coordinator begins heals through it only while self-healing is on, and otherwise
/// bounds heals by its own count only. The budget is `Send`: the coordinator begins and ends
/// heals through it on a thread of its own.
pub type HealBudgetFactory = Rc<
    dyn Fn(
        &str,
        &bongos_hosted_model::SelfHealing,
        bool,
        &mut App,
    ) -> Option<Box<dyn bongos_hosted_model::healing::HealBudget + Send>>,
>;

/// Answers whether a heal is in flight for any of `runs` (the runs of one lane) of the project
/// with id `project` (the supervision crate, which sits above this one, holds the heal
/// coordinators). Asked only while self-healing is on.
pub type HealingProbe = Rc<dyn Fn(&str, &[String], &mut App) -> bool>;

/// Builds the triggers fired for a stop of `project` (the pools crate, which sits above this one,
/// knows the project's halt and alert triggers). Made whether or not self-healing is on.
pub type StopTriggersFactory =
    Rc<dyn Fn(&str, &mut App) -> Box<dyn bongos_hosted_model::healing::StopTriggers + Send>>;

/// The hook that builds a project's stop triggers: never absent, it fires nothing until the pools
/// crate sets the real one.
struct StopTriggersHook(StopTriggersFactory);

impl Default for StopTriggersHook {
    fn default() -> Self {
        StopTriggersHook(Rc::new(|_, _| {
            Box::new(bongos_hosted_model::healing::NoStopTriggers)
        }))
    }
}

/// Answers whether a give-back writes the changed-file records of the tasks it pushed (the pools
/// crate, which sits above this one, knows the `queues.fix_scope` setting).
pub type ChangedRecordsHook = Rc<dyn Fn(&App) -> bool>;

#[derive(Default)]
struct HostedHooks {
    stop_triggers: StopTriggersHook,
    observers: Vec<HostedSettingsObserver>,
    preflight: Option<RunnerPreflight>,
    verify: Option<RunnerVerify>,
    pass_triggers: Option<PassTriggersFactory>,
    pass_holds: Option<PassHoldsFactory>,
    item_give_back: Option<ItemGiveBackFactory>,
    pass_queues: Option<PassQueuesFactory>,
    pass_watch: Option<PassWatchFactory>,
    stop_sink: Option<StopSinkFactory>,
    heal_budget: Option<HealBudgetFactory>,
    healing_probe: Option<HealingProbe>,
    changed_records: Option<ChangedRecordsHook>,
    /// The hosted settings last told to the observers, by project id.
    last: HashMap<String, Option<HostedSettings>>,
    /// The projects whose hosted settings are re-read on every repository event.
    watched: BTreeSet<String>,
}

impl Global for HostedHooks {}

/// Adds an observer of the hosted settings (the profile crate sets the engine-only secrets).
pub fn on_hosted_settings(observer: HostedSettingsObserver, cx: &mut App) {
    cx.default_global::<HostedHooks>().observers.push(observer);
}

/// Sets what `github preflight` runs.
pub fn set_runner_preflight(preflight: RunnerPreflight, cx: &mut App) {
    cx.default_global::<HostedHooks>().preflight = Some(preflight);
}

/// Sets what the profile check of `github verify-job` runs.
pub fn set_runner_verify(verify: RunnerVerify, cx: &mut App) {
    cx.default_global::<HostedHooks>().verify = Some(verify);
}

/// Sets what builds the trigger step of the dispatcher pass (the pools crate, which sits above
/// this one, sweeps the timers and the push triggers).
pub fn set_pass_triggers(factory: PassTriggersFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_triggers = Some(factory);
}

/// Sets what builds the dead-hold step of the dispatcher pass (the pools crate, which sits above
/// this one, owns the pool records and their declarations).
pub fn set_pass_holds(factory: PassHoldsFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_holds = Some(factory);
}

/// Sets what builds the queue-item give-back of the dispatcher pass's health step (the pools
/// crate, which sits above this one, owns the queue records).
pub fn set_item_give_back(factory: ItemGiveBackFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().item_give_back = Some(factory);
}

/// Sets what names the queues the dispatcher pass reads for the links of their fixes (the pools
/// crate, which sits above this one, knows the `queues.links` setting).
pub fn set_pass_queues(factory: PassQueuesFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_queues = Some(factory);
}

/// Sets what says whether a give-back writes the changed-file records (the pools crate, which
/// sits above this one, knows the `queues.fix_scope` setting).
pub fn set_changed_records(hook: ChangedRecordsHook, cx: &mut App) {
    cx.default_global::<HostedHooks>().changed_records = Some(hook);
}

/// Whether a give-back writes the changed-file records: what the hook says, off while none is
/// set.
pub fn changed_records_on(cx: &App) -> bool {
    cx.try_global::<HostedHooks>()
        .and_then(|hooks| hooks.changed_records.clone())
        .is_some_and(|hook| hook(cx))
}

/// Sets what builds the watchers step of the dispatcher pass (the supervision crate, which sits
/// above this one, knows the shipped declarations and the watch settings).
pub fn set_pass_watch(factory: PassWatchFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_watch = Some(factory);
}

/// Sets what builds the sink stops are filed through (the pools crate, which sits above this one,
/// files them in the fix queue).
pub fn set_stop_sink(factory: StopSinkFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().stop_sink = Some(factory);
}

/// The sink to file stops of `project` through, or `None` when none is set, self-healing is off
/// or the queue is not ready. `unattended_approvals` is the hosted setting `approvals.unattended`.
pub fn stop_sink(
    project: &str,
    settings: &bongos_hosted_model::SelfHealing,
    unattended_approvals: bool,
    cx: &mut App,
) -> Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>> {
    let factory = cx.default_global::<HostedHooks>().stop_sink.clone()?;
    factory(project, settings, unattended_approvals, cx)
}

/// Sets what builds the triggers fired for a stop (the pools crate, which sits above this one,
/// fires the project's halt and alert triggers).
pub fn set_stop_triggers(factory: StopTriggersFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().stop_triggers = StopTriggersHook(factory);
}

/// The triggers to fire for a stop of `project`, on or off; fires nothing when none are set.
pub fn stop_triggers(
    project: &str,
    cx: &mut App,
) -> Box<dyn bongos_hosted_model::healing::StopTriggers + Send> {
    let factory = cx.default_global::<HostedHooks>().stop_triggers.0.clone();
    factory(project, cx)
}

/// Sets what builds the bound on the heals of a stop (the pools crate, which sits above this one,
/// keeps it on the stop's item of the fix queue).
pub fn set_heal_budget(factory: HealBudgetFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().heal_budget = Some(factory);
}

/// The bound on the heals of `project`'s stops under `settings`, on or off (see
/// [`HealBudgetFactory`]), or `None` when none is set or the queues cannot be reached.
/// `unattended_approvals` is the hosted setting `approvals.unattended`.
pub fn heal_budget(
    project: &str,
    settings: &bongos_hosted_model::SelfHealing,
    unattended_approvals: bool,
    cx: &mut App,
) -> Option<Box<dyn bongos_hosted_model::healing::HealBudget + Send>> {
    let factory = cx.default_global::<HostedHooks>().heal_budget.clone()?;
    factory(project, settings, unattended_approvals, cx)
}

/// Sets what `github healing` asks whether a heal is in flight (the supervision crate, which sits
/// above this one, answers from its heal coordinators).
pub fn set_healing_probe(probe: HealingProbe, cx: &mut App) {
    cx.default_global::<HostedHooks>().healing_probe = Some(probe);
}

/// Whether a heal is in flight for any of `runs` of `project`; `false` when no probe is set.
pub fn heal_in_flight(project: &str, runs: &[String], cx: &mut App) -> bool {
    let Some(probe) = cx.default_global::<HostedHooks>().healing_probe.clone() else {
        return false;
    };
    probe(project, runs, cx)
}

/// The answer of `github healing` for a lane with `runs`: no while self-healing is off, whatever
/// the probe says.
fn heal_answer_found(enabled: bool, project: &str, runs: &[String], cx: &mut App) -> bool {
    enabled && !runs.is_empty() && heal_in_flight(project, runs, cx)
}

/// The hosted settings of `project` as last told to the observers; `None` when they were never
/// read in this process or the project has no hosted settings file.
pub fn last_hosted_settings(project: &str, cx: &App) -> Option<HostedSettings> {
    cx.try_global::<HostedHooks>()?.last.get(project)?.clone()
}

/// Tells the observers `settings` of `project` when they differ from the last told.
fn hosted_settings_read(project: &str, settings: Option<HostedSettings>, cx: &mut App) {
    let hooks = cx.default_global::<HostedHooks>();
    if hooks.last.get(project) == Some(&settings) {
        return;
    }
    hooks.last.insert(project.to_string(), settings.clone());
    let observers = hooks.observers.clone();
    for observer in observers {
        observer(settings.as_ref(), cx);
    }
}

/// Re-reads the hosted settings of `repo` at the commit it shows on every event of the
/// repository, from now on, so a change of them reaches the observers before the next job.
fn watch_hosted_settings(repo: &ProjectRepo, cx: &mut App) {
    let project = repo.location().id.clone();
    if !cx
        .default_global::<HostedHooks>()
        .watched
        .insert(project.clone())
    {
        return;
    }
    let mut events = repo.repo_events();
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        use futures::StreamExt as _;
        while events.next().await.is_some() {
            let read = hosted_settings_readable(&repo, hosted_read_async(&cx)).await;
            cx.update(|cx| hosted_settings_read_kept(&project, read, cx));
        }
    })
    .detach();
}

/// The hosted settings of `repo` at the commit it shows; `None` when there are none or they
/// cannot be read.
async fn hosted_settings_shown(repo: &ProjectRepo, read: HostedRead) -> Option<HostedSettings> {
    hosted_settings_readable(repo, read).await.flatten()
}

/// The hosted settings of `repo` at the commit it shows: `Some(None)` when the project has none,
/// and `None` when they cannot be read (no commit, a failed read, a file that does not parse), so
/// the observers keep the last good settings rather than lose the engine-only secrets.
async fn hosted_settings_readable(
    repo: &ProjectRepo,
    read: HostedRead,
) -> Option<Option<HostedSettings>> {
    let commit = repo.shown_commit().await.ok()?.0;
    let path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let text = file_at(repo, &commit, &path).await.ok()?;
    settings_of_file_placed(text.as_deref(), read.budget, &read.wiring)
}

/// Whether `github_lanes.job_budget` is on; on when no settings are registered, as the default
/// has it.
pub fn job_budget(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_none_or(|settings| settings.job_budget)
}

pub(crate) fn job_budget_async(cx: &gpui::AsyncApp) -> bool {
    cx.update(|cx| job_budget(cx))
}

/// What reading the hosted settings needs from the app: whether the job budget is on, and the
/// engine wiring that takes the spread limit the file gives.
pub(crate) struct HostedRead {
    budget: bool,
    wiring: std::sync::Arc<bongos_workflow::extensions::EngineWiring>,
}

pub(crate) fn hosted_read_async(cx: &gpui::AsyncApp) -> HostedRead {
    cx.update(|cx| HostedRead {
        budget: job_budget(cx),
        wiring: bongos_workflow::extensions::EngineExtensions::update(cx, |extensions| {
            extensions.wiring.clone()
        }),
    })
}

/// The settings that shape the plan [`load`] builds, read together from `github_lanes`: the job
/// budget, the warm setup and the cache limits. All are on when no settings are registered, as the
/// default has it.
#[derive(Clone, Copy, Debug)]
pub struct PlanSettings {
    /// `github_lanes.job_budget`.
    pub budget: bool,
    /// `github_lanes.warm_setup`.
    pub warm_setup: bool,
    /// `github_lanes.cache_limits`.
    pub cache_limits: bool,
    /// `workflows.scoped_tokens`: the requirements list the tokens and their holders.
    pub scoped_tokens: bool,
}

/// The plan settings now in `cx`.
pub fn plan_settings(cx: &App) -> PlanSettings {
    let settings = GithubLanesSettings::try_get(cx);
    PlanSettings {
        budget: settings.is_none_or(|settings| settings.job_budget),
        warm_setup: settings.is_none_or(|settings| settings.warm_setup),
        cache_limits: settings.is_none_or(|settings| settings.cache_limits),
        scoped_tokens: bongos_workflow::WorkflowsSettings::try_get(cx)
            .is_some_and(|settings| settings.scoped_tokens),
    }
}

pub fn plan_settings_async(cx: &gpui::AsyncApp) -> PlanSettings {
    cx.update(|cx| plan_settings(cx))
}

/// The most branches one fan-out may start and the name of the setting behind it: the settings'
/// own limit, or under the job budget the derived one (which no kind list changes).
pub(crate) fn spread_limit_of(settings: &HostedSettings, budget: bool) -> (u32, String) {
    let (written, name) = settings.spread_limit();
    if !budget {
        return (written, name.to_string());
    }
    let derived = bongos_hosted_model::budget::derive(settings, &[])
        .spread_limit
        .number;
    let name = if derived == written {
        name
    } else {
        "caps.hosted_jobs"
    };
    (derived, name.to_string())
}

/// The cap on fan jobs: `caps.fan_out`, or under the job budget the derived one.
pub(crate) fn fan_out_of(settings: &HostedSettings, budget: bool) -> u32 {
    if budget {
        bongos_hosted_model::budget::derive(settings, &[])
            .fan_out
            .number
    } else {
        settings.caps.fan_out
    }
}

/// [`settings_of_file`], and the spread limit the workflow validator checks is set from the
/// result: cleared when there is no file or it does not parse.
///
/// With the job budget on (`budget`) the limit is the derived one ([`spread_limit_of`]).
pub(crate) fn settings_of_file_placed(
    text: Option<&str>,
    budget: bool,
    wiring: &bongos_workflow::extensions::EngineWiring,
) -> Option<Option<HostedSettings>> {
    let read = settings_of_file(text);
    let limit = read.as_ref().and_then(Option::as_ref).map(|settings| {
        let (max_branches, setting) = spread_limit_of(settings, budget);
        bongos_workflow::fan_placement::SpreadLimit {
            max_branches,
            setting,
            work_minutes: Some((settings.fan.job_minutes, "fan.job_minutes".to_string())),
        }
    });
    wiring.set_spread_limit(limit);
    read
}

/// The settings of the hosted file's text (`None` when there is no file): `Some(None)` for no
/// file, `None` for a file that does not parse.
pub(crate) fn settings_of_file(text: Option<&str>) -> Option<Option<HostedSettings>> {
    match text {
        None => Some(None),
        Some(text) => HostedSettings::parse(text).ok().map(Some),
    }
}

/// Tells the observers what a read gave, unless it failed: a failed read keeps the last good
/// settings (an unreadable `github.toml` never empties the engine-only secrets).
pub(crate) fn hosted_settings_read_kept(
    project: &str,
    read: Option<Option<HostedSettings>>,
    cx: &mut App,
) {
    if let Some(settings) = read {
        hosted_settings_read(project, settings, cx);
    }
}

/// The file of the triggers, inside [`DEFINITIONS_DIR`] (the pools crate names it too).
pub const TRIGGERS_DEFINITIONS_FILE: &str = "triggers/triggers.toml";

/// The file of the queues, inside [`DEFINITIONS_DIR`] (the pools crate names it too).
pub const QUEUES_DEFINITIONS_FILE: &str = "queues/queues.toml";

/// The file of the pools, inside [`DEFINITIONS_DIR`] (the pools crate names it too).
pub const POOLS_DEFINITIONS_FILE: &str = "pools/pools.toml";

/// The text of the triggers file at `commit`; empty when there is none or it cannot be read.
async fn triggers_text_at(repo: &ProjectRepo, commit: &str) -> String {
    definitions_text_at(repo, commit, TRIGGERS_DEFINITIONS_FILE).await
}

/// The text of the definitions file `file` (relative to [`DEFINITIONS_DIR`]) at `commit`; empty
/// when there is none or it cannot be read.
async fn definitions_text_at(repo: &ProjectRepo, commit: &str, file: &str) -> String {
    let path = format!("{DEFINITIONS_DIR}/{file}");
    file_at(repo, commit, &path)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// The folder of the watcher declarations and scripts, inside [`DEFINITIONS_DIR`].
const WATCHERS_FOLDER: &str = "watchers";

/// Every file under `watchers/` at `commit`, text by path relative to [`DEFINITIONS_DIR`] (as the
/// watcher host reads them at its verified commit).
pub(crate) async fn watcher_files_at(
    repo: &ProjectRepo,
    commit: &str,
) -> Result<BTreeMap<String, String>, String> {
    let repository = &repo.location().repository;
    let folder = format!("{DEFINITIONS_DIR}/{WATCHERS_FOLDER}");
    let listed = repo
        .git()
        .run_raw(
            repository,
            &["ls-tree", "-r", "-z", "--name-only", commit, "--", &folder],
        )
        .await
        .map_err(|error| format!("{error:#}"))?;
    let mut files = BTreeMap::new();
    for path in listed
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = String::from_utf8_lossy(path).into_owned();
        let Some(relative) = path
            .strip_prefix(DEFINITIONS_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            continue;
        };
        let text = repo
            .git()
            .run_raw(repository, &["show", &format!("{commit}:{path}")])
            .await
            .map_err(|error| format!("{error:#}"))?;
        files.insert(
            relative.to_string(),
            String::from_utf8_lossy(&text).into_owned(),
        );
    }
    Ok(files)
}

/// The branches the `push` triggers of `triggers_text` watch; none when the text does not parse.
pub fn push_branches(triggers_text: &str) -> Vec<bongos_hosted_model::plan::PushBranch> {
    let Ok(parsed) = bongos_pools_model::parse_triggers(triggers_text) else {
        return Vec::new();
    };
    parsed
        .decls
        .iter()
        .filter_map(|decl| match &decl.on {
            bongos_pools_model::On::Push { repository, branch } => {
                Some(bongos_hosted_model::plan::PushBranch {
                    repository: repository.clone(),
                    branch: branch.clone(),
                })
            }
            _ => None,
        })
        .collect()
}

/// The paths of `repository`'s clone that a restored keyed cache holds; a refused path is logged.
fn lane_clone_keep(plan: &HostedPlan, repository: &str) -> Vec<String> {
    let (kept, refused) = clone_keep_report(plan, repository);
    for (path, reason) in refused {
        log::warn!("github: cache path {path:?} of repository {repository} is not kept: {reason}");
    }
    kept
}

/// `github prepare`: the hosted settings to the observers (the engine-only secrets), the clones
/// of the declared code repositories under `<state dir>/repositories`, and the credential helper
/// of the project checkout for the project token.
pub(crate) fn prepare(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let project = repo.location().id.clone();
        let read = hosted_settings_readable(&repo, hosted_read_async(&cx)).await;
        cx.update(|cx| {
            hosted_settings_read_kept(&project, read, cx);
            watch_hosted_settings(&repo, cx);
        });
        let loaded = load(&repo, true, plan_settings_async(&cx)).await?;
        cx.update(|cx| {
            mark_give_back_consumer(cx);
            install_fan_seam(&repo, &loaded, cx);
        });
        // What the evidence of this job's runs is scrubbed of: the job's secrets and the
        // private repositories' names.
        set_process_scrub_source(EvidenceScrubSource::of(
            &loaded.hosted,
            &loaded.plan,
            loaded.options.project_repository.as_ref(),
        ));
        // A workflow's writes to the project are scrubbed with the same scrub: secrets never
        // land in a document, and no log, result or refusal of a write names a private
        // repository. Set on the hosted job only (this verb), never on the desktop.
        let scrub = process_scrub().map_err(|error| anyhow!("{error}"))?;
        cx.update(|cx| crate::hosted_write_filter::install(scrub.clone(), cx));
        let headless = std::env::current_exe().context("finding this executable")?;
        let repositories: Vec<Repository> = loaded
            .plan
            .repositories
            .iter()
            .map(|repository| Repository {
                name: repository.name.clone(),
                url: repository.url.clone(),
                token_variable: repository.token.clone(),
                keep: lane_clone_keep(&loaded.plan, &repository.name),
            })
            .collect();
        let clones = checkouts::prepare(paths::state_dir(), &headless, &repositories)
            .await
            .map_err(|error| anyhow!("{}", scrub.text(&error.to_string())))?;
        if let Some(token) = loaded.hosted.tokens.project.as_deref() {
            checkouts::configure_checkout(&repo.location().repository, token, &headless).await?;
            // The documents view of this job's runs is fetched from the project repository with
            // the project token; it is read only while `workflows.project_writes` is on.
            let url = repo
                .git()
                .run(
                    &repo.location().repository,
                    &["remote", "get-url", "origin"],
                )
                .await
                .ok()
                .map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty());
            // With a project token, documents are never read from the local main instead. The
            // git error is left out: it may name the remote with its credentials.
            let Some(url) = url else {
                anyhow::bail!(
                    "the project repository at {} has no origin URL to read its documents from",
                    repo.location().repository.display()
                );
            };
            let documents = bongos_hosted::documents_view::ProjectDocuments::new(
                paths::state_dir(),
                &url,
                token,
                &headless,
                &clones,
            )
            .map_err(|error| anyhow!("{}", scrub.text(&error.to_string())))?
            .scrubbed(scrub);
            // The same source reads the documents view and the record logs.
            let source =
                Arc::new(bongos_workflow::documents_source::HostedDocumentsSource::new(documents));
            cx.update(|cx| {
                bongos_workflow::project_writes::set_documents_source(source.clone(), cx);
                bongos_workflow::project_writes::set_records_source(source, cx);
            });
        } else {
            // With no project token records can neither land nor be read: both are refused.
            cx.update(crate::hosted_write_filter::install_without_token);
        }
        Ok(json!({
            "message": format!("prepared: {} code repositories", clones.len())
        }))
    })
}

/// Tells the workflow engine of this hosted job that the job reads its runs' give-backs from the
/// lanes' status and cancels them, so a run reaching a give-back end waits for that cancel. Set
/// whether or not a fan placement seam is installed ([`install_fan_seam`]).
fn mark_give_back_consumer(cx: &mut App) {
    if let Some(engine) = bongos_workflow::WorkflowEngine::ensure(cx) {
        engine
            .lifecycle()
            .runtime_mut()
            .set_give_back_consumer(true);
    }
}

/// The placement conditions of this engine for `repo` under `loaded`'s hosted settings.
fn fan_conditions(repo: &ProjectRepo, loaded: &Loaded, cx: &App) -> crate::fan_seam::Conditions {
    crate::fan_seam::Conditions {
        runner_label: crate::EngineScope::current(cx).runner,
        remote: bongos_work_engine::branch_sync::shares_remotely(Some(repo)),
        fan_out_setting: GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.fan_out),
        dispatch: loaded.hosted.switches.dispatch,
        fan_cap: fan_out_of(&loaded.hosted, job_budget(cx)),
    }
}

/// Installs the fan placement seam into the workflow engine of this hosted lane job when every
/// placement condition holds ([`crate::fan_seam`]); otherwise every spread fan-out runs inside its
/// run. The seam's store is the remote shared state, its git each declared code repository's
/// clone, and its forge the one the workflows run on.
fn install_fan_seam(repo: &ProjectRepo, loaded: &Loaded, cx: &mut App) {
    let conditions = fan_conditions(repo, loaded, cx);
    if let Err(why) = conditions.check() {
        log::info!("github: spread fan-outs run inside their runs: {why}");
        return;
    }
    let remote = match crate::host::remote_authority(repo, cx) {
        Ok(Some(remote)) => remote,
        Ok(None) => return,
        Err(error) => {
            log::warn!("github: no fan placement: {error:#}");
            return;
        }
    };
    let Some(engine) = bongos_workflow::WorkflowEngine::ensure(cx) else {
        return;
    };
    let settings = loaded.hosted.clone();
    let budget = job_budget(cx);
    let workflows = workflow_repository(loaded);
    let tokens: BTreeMap<String, String> = loaded
        .plan
        .repositories
        .iter()
        .map(|repository| (repository.name.clone(), repository.token.clone()))
        .collect();
    let state = remote.state;
    let parts: crate::fan_seam::PartsFactory = Arc::new(move |repository: &str| {
        let token = tokens
            .get(repository)
            .ok_or_else(|| format!("the code repository '{repository}' is not declared"))?;
        let repo = workflows
            .clone()
            .ok_or("the repository the workflows run in is not known")?;
        let git_dir = paths::state_dir()
            .join(checkouts::REPOSITORIES_DIR)
            .join(repository)
            .join(".git");
        let headless = std::env::current_exe().ok();
        Ok(crate::fan_seam::SeamParts {
            store: Box::new(PassState {
                state: state.clone(),
                code: None,
            }),
            git: Box::new(crate::fan_seam::RepositoryGit::new(
                git_dir,
                Some(token),
                headless.as_deref(),
            )),
            clock: Box::new(crate::fan_seam::SystemClock),
            forge: Arc::new(GhForge::new()),
            repo,
            call: actions_call(),
        })
    });
    let slot = cx.default_global::<crate::fan_seam::FanSeamSlot>();
    let mut lifecycle = engine.lifecycle();
    let installed = slot
        .0
        .install(lifecycle.runtime_mut(), &conditions, |label| {
            crate::fan_seam::FanSeam::new(
                crate::fan_seam::SeamConfig {
                    settings,
                    label: label.to_string(),
                    driver: HostedRun::from_env(),
                    class: bongos_hosted_model::dispatch::WorkClass::Step,
                    tick: crate::fan_seam::DEFAULT_TICK,
                    budget,
                },
                parts,
            )
        });
    if installed == crate::fan_seam::Installed::New {
        log::info!("github: spread fan-outs are placed in hosted jobs");
    }
}

/// `github preflight`: the runner preflight the profile crate set, then the agent's health read
/// again; nothing when none is set.
pub(crate) fn preflight(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let project = repo.location().id.clone();
        let check = cx.update(|cx| {
            let hook = cx.try_global::<HostedHooks>()?.preflight.clone()?;
            Some(hook(&project, cx))
        });
        match check {
            None => Ok(json!({ "message": "no runner preflight" })),
            Some(check) => {
                check.await.map_err(|problems| {
                    // The problems may name a private repository: scrubbed with the job's
                    // scrub. Before `github prepare` (no plan loaded, so no private names are
                    // known) there is no scrub and the problems are answered as they are.
                    match process_scrub() {
                        Ok(scrub) => anyhow!("{}", scrub.text(&problems)),
                        Err(_) => anyhow!(problems),
                    }
                })?;
                // The preflight's install steps may have installed the agent CLI: read its
                // health again before the lane starts.
                cx.update(bongos_workflow::engine::refresh_claude_check)
                    .await;
                Ok(json!({ "message": "the runner preflight passed" }))
            }
        }
    })
}

/// What `github give-back` is asked: who calls it and how the job ended.
struct GiveBackAsk {
    /// The lane kind; read from the engine id (`hosted-<kind>-<slot>`) when not given.
    kind: Option<String>,
    /// `None` for `mark-end`: only the class of the claim's release is set.
    caller: Option<Caller>,
    outcome: JobOutcome,
    pause_until: Option<u64>,
}

impl GiveBackAsk {
    fn parse(payload: &Value) -> Result<Self> {
        let kind = payload["kind"].as_str().map(str::to_string);
        let caller_word = payload["caller"].as_str().unwrap_or("start");
        let caller = match caller_word {
            "mark-end" => None,
            word => Some(
                Caller::parse(word)
                    .with_context(|| format!("github give-back: {word} is not a caller"))?,
            ),
        };
        let outcome = match payload["outcome"].as_str().unwrap_or("at-rest") {
            "at-rest" => JobOutcome::AtRest,
            "halted" => JobOutcome::Halted,
            "deferred" => JobOutcome::Deferred,
            word => JobOutcome::Ended(
                parse_class(word)
                    .with_context(|| format!("github give-back: {word} is not an end class"))?,
            ),
        };
        Ok(Self {
            kind,
            caller,
            outcome,
            pause_until: payload["until"].as_u64(),
        })
    }
}

/// The lane kind of a hosted engine id, `hosted-<kind>-<slot>`.
fn kind_of_engine(engine: &str) -> Option<String> {
    let rest = engine.strip_prefix("hosted-")?;
    let (kind, slot) = rest.rsplit_once('-')?;
    (!kind.is_empty() && slot.parse::<u32>().is_ok()).then(|| kind.to_string())
}

/// One task the give-back may push: where its branch syncs, and the worktree of its live job.
struct PushTarget {
    target: bongos_work_engine::branch_sync::SyncTarget,
    branch: String,
    work: Option<bongos_work_engine::branch_sync::RunWork>,
    /// What the last snapshot of `work` must not hold: the job's documents view and writes.
    guard: bongos_work_engine::branch_sync::SnapshotGuard,
    /// The default branch the repository declares, which the changed-file record is listed
    /// against; `None` when it declares none.
    base: Option<String>,
}

/// The last run of a task as the give-back read it: what its stop facts are made of.
#[derive(Clone)]
pub(crate) struct LastRunRead {
    pub run: String,
    pub workflow: String,
    pub state: bongos_workflow_model::record::RunState,
}

/// The facts of the stop a run ended on, from its replayed state: the failure of its end (or
/// of a step it is held on), and the stop-list item of a blocked step. `None` when the run did
/// not stop, or its end heals by itself (a lost runner, the job time limit, a cancel, a usage
/// limit, a stall, an overrun). With `tests` (the job's scrub, given with
/// `github_lanes.run_reporting` on) the facts list the failing tests of the run's checks nodes,
/// each line scrubbed; without it they list none, so a name is never filed unscrubbed.
pub(crate) fn stop_facts_of(
    task: &str,
    last: &LastRunRead,
    tests: Option<&Scrub>,
) -> Option<bongos_hosted_model::healing::StopFacts> {
    use bongos_hosted_model::healing::{StopExtra, StopFacts, StopSource, cap_tests};
    let state = &last.state;
    if state.cancelled {
        return None;
    }
    let failure = match &state.ended {
        Some((bongos_workflow_model::record::EndState::Failed, failure)) => failure.as_ref(),
        _ => None,
    }
    .or_else(|| state.held.values().next());
    let stop_item = state.blocked.values().next().map(|item| item.id.clone());
    let (reason, class) = match (failure, &stop_item) {
        (Some(failure), _) => (
            failure.reason.label().to_string(),
            failure.class.label().to_string(),
        ),
        (None, Some(_)) => ("blocked".to_string(), "task".to_string()),
        (None, None) => return None,
    };
    if StopFacts::is_automatic(&reason) {
        return None;
    }
    let mut extra = StopExtra::default();
    if let Some(scrub) = tests {
        let lines = bongos_workflow_model::failing_tests::of(state);
        if !lines.is_empty() {
            (extra.tests, extra.tests_more) = cap_tests(lines.iter().map(|line| scrub.text(line)));
        }
    }
    Some(StopFacts {
        run: Some(last.run.clone()),
        workflow: Some(last.workflow.clone()),
        task: Some(task.to_string()),
        reason,
        class,
        source: match stop_item {
            Some(item) => StopSource::Deferred {
                stop_item: Some(item),
            },
            None => StopSource::Halt,
        },
        evidence: Some(format!(
            "hosted/{}",
            bongos_hosted::evidence::evidence_name(&last.run)
        )),
        extra,
    })
}

/// The facts of the stop run `run` of a task ended on, as the give-back of its lane reads them
/// ([`stop_facts_of`]); `None` for a run of no task, an unknown run or one that did not stop.
pub fn run_stop_facts(run: &str, cx: &App) -> Option<bongos_hosted_model::healing::StopFacts> {
    let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
    let lifecycle = engine.lifecycle();
    let record = lifecycle.record(run)?;
    let task = record.subject.task_id()?.to_string();
    let last = LastRunRead {
        run: run.to_string(),
        workflow: record.workflow.clone(),
        state: lifecycle.state(run)?,
    };
    stop_facts_of(&task, &last, tests_scrub(cx).as_ref())
}

/// The scrub the failing tests of a stop are filed through: the job's, with
/// `github_lanes.run_reporting` on; `None` while it is off or before `github prepare` set the
/// scrub source, and then no test is filed.
fn tests_scrub(cx: &App) -> Option<Scrub> {
    tests_scrub_of(run_reporting(cx), process_scrub)
}

/// [`tests_scrub`] with the setting `reporting` and the job's `scrub`, asked for only when on.
pub(crate) fn tests_scrub_of(
    reporting: bool,
    scrub: impl FnOnce() -> Result<Scrub, String>,
) -> Option<Scrub> {
    reporting.then(|| scrub().ok()).flatten()
}

/// The newest run of each of `tasks` in the engine's lifecycle, read for the stop facts.
fn last_runs_of(tasks: &[String], cx: &App) -> BTreeMap<String, LastRunRead> {
    let mut reads = BTreeMap::new();
    let Some(engine) = cx.try_global::<bongos_workflow::WorkflowEngine>() else {
        return reads;
    };
    let lifecycle = engine.lifecycle();
    for task in tasks {
        let newest = lifecycle
            .all_runs()
            .into_iter()
            .filter(|run| {
                lifecycle
                    .record(run)
                    .is_some_and(|record| record.subject.task_id() == Some(task.as_str()))
            })
            .max();
        let Some(run) = newest else { continue };
        let (Some(record), Some(state)) = (lifecycle.record(&run), lifecycle.state(&run)) else {
            continue;
        };
        let workflow = record.workflow.clone();
        reads.insert(
            task.clone(),
            LastRunRead {
                run,
                workflow,
                state,
            },
        );
    }
    reads
}

/// The state a halted or deferred job's release keeps: halted, with the owner's prepared commit
/// and finished work as the engine kept them.
pub(crate) fn kept_halted(
    kept: Option<&crate::remote_claims::KeptState>,
) -> crate::remote_claims::KeptState {
    crate::remote_claims::KeptState {
        state: bongos_lanes_model::OwnerState::Halted,
        prepared_commit: kept.and_then(|kept| kept.prepared_commit.clone()),
        finished: kept.map(|kept| kept.finished.clone()).unwrap_or_default(),
        finished_todos: kept
            .map(|kept| kept.finished_todos.clone())
            .unwrap_or_default(),
    }
}

/// The give-back's seams over this engine host: everything the app gives is read before the
/// give-back runs on a thread of its own, where each call blocks on the store, git or the forge.
/// The refresh and the dispatch of the dispatcher are asked for here and made after it, in order.
struct HostGiveBack {
    remote: RemoteAuthority,
    lane: bongos_lanes_model::LaneId,
    held: Result<Option<Held>, String>,
    /// The leaf the lane works ahead of its parent, as `held` is read.
    ahead: Result<Option<Held>, String>,
    local: Vec<String>,
    targets: BTreeMap<String, PushTarget>,
    kept: BTreeMap<String, crate::remote_claims::KeptState>,
    max_attempts: u32,
    max_limit_ends: u32,
    max_give_backs: u32,
    waiter: crate::remote_claims::ExecutorWaiter,
    forge: GhForge,
    call: CallOptions,
    repository: Option<RepoRef>,
    wants_refresh: bool,
    wants_dispatch: bool,
    /// The id of the hosted run this job belongs to, whose cancel record a cancel give-back
    /// deletes.
    run_id: Option<String>,
    /// The last run of each task, for [`GiveBackSeams::stop_facts`].
    last_runs: BTreeMap<String, LastRunRead>,
    /// The scrub the stop facts' failing tests go through ([`stop_facts_of`]); `None` with
    /// `github_lanes.run_reporting` off or no scrub source, and then no test is listed.
    tests_scrub: Option<Scrub>,
    /// The sink a halted or deferred job's stop is filed through; `None` while self-healing is
    /// off or no sink can be made, and then no stop is filed.
    sink: Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
    /// The project's halt and alert triggers, fired for a stop whether or not self-healing is on.
    triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
    /// What the final evidence is written with; `None` while self-healing is off, and then no
    /// evidence is written.
    evidence: Option<GiveBackEvidence>,
    /// Whether the changed-file records are written (`queues.fix_scope`, read once on the app's
    /// thread through [`changed_records_on`]).
    changed_records: bool,
    /// The tasks whose push this give-back made pushed a branch: only these get a record.
    pushed: BTreeSet<String>,
}

impl GiveBackSeams for HostGiveBack {
    fn record_changed(&mut self, task: &str) -> Result<bool, String> {
        if !self.changed_records {
            return Ok(false);
        }
        // A task with no branch in a repository with a URL, or no local branch, pushed nothing.
        let Some(push) = self.targets.get(task) else {
            return Ok(false);
        };
        if !self.pushed.contains(task) {
            return Ok(false);
        }
        write_changed_record(
            self.remote.state.as_ref(),
            self.remote.retry,
            &self.waiter,
            task,
            &push.target,
            &push.branch,
            push.base.as_deref(),
        )
    }

    fn fire_stop_triggers(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.triggers.fire(facts)
    }

    fn push_evidence(&mut self, task: &str) -> Result<bool, String> {
        let Some(evidence) = self.evidence.as_ref() else {
            return Ok(false);
        };
        let scrub = evidence.scrub.as_ref().map_err(Clone::clone)?;
        evidence_now(
            &evidence.writer,
            &evidence.healing,
            evidence.now,
            evidence.sources.get(task),
            scrub,
            true,
            self.remote.state.as_ref(),
            self.remote.retry,
            evidence.waiter.as_ref(),
        )
    }

    fn stop_facts(&mut self, task: &str) -> Option<bongos_hosted_model::healing::StopFacts> {
        stop_facts_of(task, self.last_runs.get(task)?, self.tests_scrub.as_ref())
    }

    fn files_stops(&self) -> bool {
        self.sink.is_some()
    }

    fn file_stop(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<bongos_hosted_model::healing::Filed, String> {
        match self.sink.as_mut() {
            Some(sink) => sink.file(facts),
            None => Err("no stop sink".to_string()),
        }
    }

    fn halted_unheld(&mut self, task: &str) -> Result<bool, String> {
        smol::block_on(crate::remote_claims::halted_unheld(
            self.remote.state.as_ref(),
            &bongos_lanes_model::TaskId::new(task.to_string()),
        ))
        .map_err(|error| error.to_string())
    }

    fn hold(&mut self, task: &str, item: &str) -> Result<bool, String> {
        smol::block_on(crate::remote_claims::hold_halted(
            self.remote.state.as_ref(),
            &bongos_lanes_model::TaskId::new(task.to_string()),
            item,
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn local_tasks(&mut self) -> Vec<String> {
        self.local.clone()
    }

    fn released_usage_ends(&mut self) -> Option<u32> {
        ClaimNotes::released_usage_ends(&self.remote.engine, &self.lane)
    }

    fn held(&mut self) -> Result<Option<Held>, String> {
        self.held.clone()
    }

    fn held_ahead(&mut self) -> Result<Option<Held>, String> {
        self.ahead.clone()
    }

    fn release_ahead(&mut self, leaf: &str) -> Result<bool, String> {
        smol::block_on(crate::remote_claims::release_work_ahead(
            self.remote.state.as_ref(),
            &self.remote.engine,
            &self.lane,
            &bongos_lanes_model::TaskId::new(leaf.to_string()),
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn push(&mut self, task: &str) -> Result<(), String> {
        // A task with no branch in a repository with a URL has nothing to push.
        let Some(push) = self.targets.get(task) else {
            return Ok(());
        };
        let ending = bongos_work_engine::branch_sync::GiveBack {
            task_id: task.to_string(),
            branch: push.branch.clone(),
            work: push.work.clone(),
            succeeded: false,
            guard: push.guard.clone(),
        };
        // A last snapshot that fails is a failed push: the claim is not released after it.
        let pushed = smol::block_on(bongos_work_engine::branch_sync::give_back_strict(
            &push.target,
            &ending,
        ))
        .map_err(|error| error.to_string())?;
        if pushed == bongos_work_engine::branch_sync::Pushed::Pushed {
            self.pushed.insert(task.to_string());
        }
        Ok(())
    }

    fn run_class(&mut self, run: &HostedRun) -> Option<EndClass> {
        let repository = self.repository.as_ref()?;
        let id = run.run_id.parse::<u64>().ok()?;
        let info = self.forge.run_view(&self.call, repository, id).ok()?;
        Some(if info.conclusion.as_deref() == Some("timed_out") {
            EndClass::JobTimeLimit
        } else {
            EndClass::RunnerLost
        })
    }

    fn set_class(&mut self, task: &str, release: Release) {
        let engine = &self.remote.engine;
        let task_id = bongos_lanes_model::TaskId::new(task.to_string());
        match release {
            Release::Note(end) => {
                let target = self
                    .targets
                    .get(task)
                    .map(|push| (push.target.clone(), push.branch.clone()));
                let task_name = task.to_string();
                let tree: crate::remote_claims::TreeOf = std::sync::Arc::new(move || {
                    let target = target.clone();
                    let task = task_name.clone();
                    Box::pin(async move {
                        let (target, branch) = target?;
                        bongos_work_engine::branch_sync::given_back_tree(&target, &task, &branch)
                            .await
                            .inspect_err(|error| {
                                log::warn!("github: the given-back tree of {task}: {error}")
                            })
                            .ok()
                            .flatten()
                    })
                });
                ClaimNotes::clear_held_by(engine, &task_id);
                ClaimNotes::set_class(
                    engine,
                    &task_id,
                    ClaimClass {
                        end,
                        tree,
                        max_attempts: self.max_attempts,
                        max_limit_ends: self.max_limit_ends,
                        max_give_backs: self.max_give_backs,
                    },
                );
            }
            Release::KeepHalted | Release::Plain => {
                ClaimNotes::clear_class(engine, &task_id);
                ClaimNotes::clear(engine, &task_id);
                ClaimNotes::clear_held_by(engine, &task_id);
            }
            // The record's own note, read in the release's swap, names the item.
            Release::HeldByFix { item } => {
                ClaimNotes::clear_class(engine, &task_id);
                ClaimNotes::clear(engine, &task_id);
                ClaimNotes::set_held_by(engine, &task_id, item);
            }
        }
    }

    fn release(&mut self, task: &str, release: Release) -> Result<bool, String> {
        let task_id = bongos_lanes_model::TaskId::new(task.to_string());
        let kept = match release {
            Release::KeepHalted | Release::HeldByFix { .. } => {
                Some(kept_halted(self.kept.get(task)))
            }
            Release::Note(_) | Release::Plain => self.kept.get(task).cloned(),
        };
        smol::block_on(crate::remote_claims::release(
            self.remote.state.as_ref(),
            &self.remote.engine,
            &self.lane,
            &task_id,
            kept.as_ref(),
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn delete_cancel(&mut self) -> Result<bool, String> {
        let Some(run_id) = self.run_id.clone() else {
            return Ok(false);
        };
        let key = RecordKey::Hosted(cancel_name(&run_id));
        let outcome = smol::block_on(bongos_project_repo::swap_with_retry(
            self.remote.state.as_ref(),
            std::slice::from_ref(&key),
            |fresh| match fresh.get(&key) {
                None => bongos_project_repo::Decision::GiveUp,
                Some(record) => {
                    bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                        key: key.clone(),
                        expected: Some(record.version.clone()),
                        body: None,
                    }])
                }
            },
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())?;
        Ok(matches!(
            outcome,
            bongos_project_repo::SwapOutcome::Written(_)
        ))
    }

    fn write_pause(&mut self, pause: bongos_hosted::dispatch::PauseRecord) -> Result<bool, String> {
        write_pause_on(
            self.remote.state.as_ref(),
            pause,
            self.remote.retry,
            &self.waiter,
        )
    }

    fn refresh(&mut self) -> Result<(), String> {
        self.wants_refresh = true;
        Ok(())
    }

    fn dispatch_dispatcher(&mut self) -> Result<(), String> {
        self.wants_dispatch = true;
        Ok(())
    }
}

/// Writes `pause` as `hosted/pause` on `state` unless a pause until then or later is there; a
/// pause it extends keeps its `since`. Whether it wrote.
pub(crate) fn write_pause_on(
    state: &dyn bongos_project_repo::SharedState,
    pause: bongos_hosted::dispatch::PauseRecord,
    retry: bongos_project_repo_model::authority::RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
) -> Result<bool, String> {
    use bongos_hosted::dispatch::{PAUSE_RECORD, PauseRecord};
    let key = RecordKey::Hosted(PAUSE_RECORD.to_string());
    let mut failed = None;
    let outcome = smol::block_on(bongos_project_repo::swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let record = fresh.get(&key);
            let existing =
                record.and_then(|record| toml::from_str::<PauseRecord>(&record.body).ok());
            if existing
                .as_ref()
                .is_some_and(|existing| existing.until >= pause.until)
            {
                return bongos_project_repo::Decision::GiveUp;
            }
            let written = PauseRecord {
                since: existing.and_then(|existing| existing.since).or(pause.since),
                ..pause.clone()
            };
            match toml::to_string(&written) {
                Ok(body) => {
                    bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                        key: key.clone(),
                        expected: record.map(|record| record.version.clone()),
                        body: Some(body),
                    }])
                }
                Err(error) => {
                    failed = Some(error.to_string());
                    bongos_project_repo::Decision::GiveUp
                }
            }
        },
        retry,
        waiter,
    ))
    .map_err(|error| error.to_string())?;
    if let Some(error) = failed {
        return Err(error);
    }
    Ok(matches!(
        outcome,
        bongos_project_repo::SwapOutcome::Written(_)
    ))
}

/// The tries of the changed-file record's swap: the first, then one more after a lost swap
/// (with a fresh read); no more.
const CHANGED_RECORD_RETRIES: u32 = 1;

/// Writes `hosted/changed-<task>`: the names `branch` changed since its merge base with the
/// default branch (`base`, as [`bongos_work_engine::branch_sync::changed_since_base`] reads
/// it), at the version read in one swap. A swap lost to another writer reads again and tries
/// once more, never more. A record that already says the same is left alone (`Ok(false)`). A
/// failed diff or write is the error, for the give-back to report.
pub(crate) fn write_changed_record(
    state: &dyn bongos_project_repo::SharedState,
    retry: RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
    task: &str,
    target: &bongos_work_engine::branch_sync::SyncTarget,
    branch: &str,
    base: Option<&str>,
) -> Result<bool, String> {
    use bongos_hosted_model::changed::{ChangedRecord, changed_key};
    let (head, names) = smol::block_on(bongos_work_engine::branch_sync::changed_since_base(
        target, branch, base,
    ))
    .map_err(|error| format!("the changed names could not be listed: {error}"))?;
    let record = ChangedRecord::new(task, head, names);
    let body = record.to_body()?;
    let key = changed_key(task);
    let policy = RetryPolicy {
        max: CHANGED_RECORD_RETRIES,
        ..retry
    };
    let outcome = smol::block_on(bongos_project_repo::swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let current = fresh.get(&key);
            if current.is_some_and(|current| current.body == body) {
                return bongos_project_repo::Decision::GiveUp;
            }
            bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                key: key.clone(),
                expected: current.map(|current| current.version.clone()),
                body: Some(body.clone()),
            }])
        },
        policy,
        waiter,
    ))
    .map_err(|error| error.to_string())?;
    Ok(matches!(
        outcome,
        bongos_project_repo::SwapOutcome::Written(_)
    ))
}

/// The give-back over this host's seams for a claim already read, with no task branch to push
/// and no forge to ask: what the give-back verb runs, past what it reads from the app.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn give_back_over(
    remote: RemoteAuthority,
    lane: bongos_lanes_model::LaneId,
    held: Result<Option<Held>, String>,
    kept: BTreeMap<String, crate::remote_claims::KeptState>,
    last_runs: BTreeMap<String, LastRunRead>,
    tests_scrub: Option<Scrub>,
    sink: Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
    triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
    evidence: Option<GiveBackEvidence>,
    waiter: crate::remote_claims::ExecutorWaiter,
    request: &GiveBackRequest,
) -> Result<bongos_hosted::finish::GaveBack, bongos_hosted::finish::GiveBackError> {
    let mut seams = HostGiveBack {
        remote,
        lane,
        held,
        ahead: Ok(None),
        local: Vec::new(),
        targets: BTreeMap::new(),
        kept,
        max_attempts: 3,
        max_limit_ends: 6,
        max_give_backs: 3,
        waiter,
        forge: GhForge::new(),
        call: actions_call(),
        repository: None,
        wants_refresh: false,
        wants_dispatch: false,
        run_id: None,
        last_runs,
        tests_scrub,
        sink,
        triggers,
        evidence,
        changed_records: false,
        pushed: BTreeSet::new(),
    };
    bongos_hosted::finish::give_back(&mut seams, request)
}

/// [`GiveBackSeams::record_changed`] over this host's seams for `task`, pushed to `target`'s
/// `branch`, with the changed-file records on or off: what the give-back asks once the push
/// succeeded.
#[cfg(test)]
pub(crate) fn record_changed_over(
    remote: RemoteAuthority,
    task: &str,
    target: bongos_work_engine::branch_sync::SyncTarget,
    branch: &str,
    changed_records: bool,
    waiter: crate::remote_claims::ExecutorWaiter,
) -> Result<bool, String> {
    let push = PushTarget {
        target,
        branch: branch.to_string(),
        work: None,
        guard: crate::dispatch_job::snapshot_guard_of(None),
        base: None,
    };
    let mut seams = HostGiveBack {
        remote,
        lane: bongos_lanes_model::LaneId::parse("build-1").expect("a lane id"),
        held: Ok(None),
        ahead: Ok(None),
        local: Vec::new(),
        targets: BTreeMap::from([(task.to_string(), push)]),
        kept: BTreeMap::new(),
        max_attempts: 3,
        max_limit_ends: 6,
        max_give_backs: 3,
        waiter,
        forge: GhForge::new(),
        call: actions_call(),
        repository: None,
        wants_refresh: false,
        wants_dispatch: false,
        run_id: None,
        last_runs: BTreeMap::new(),
        tests_scrub: None,
        sink: None,
        triggers: Box::new(bongos_hosted_model::healing::NoStopTriggers),
        evidence: None,
        changed_records,
        pushed: BTreeSet::from([task.to_string()]),
    };
    seams.record_changed(task)
}

/// `github give-back`: [`bongos_hosted::finish::give_back`] for this engine's one lane (the job's
/// start, its end, `github finish`), or with caller `mark-end` only the class of the claim's
/// release ([`bongos_hosted::finish::mark_end`]), set before the job's deadline cancels its run.
/// It needs no lane to run: the claim is read from the remote, and a task's work is pushed by git
/// alone.
fn give_back(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let ask = match GiveBackAsk::parse(&payload) {
        Ok(ask) => ask,
        Err(error) => return Task::ready(Err(error)),
    };
    let remote = crate::host::remote_authority(&repo, cx);
    let runner = crate::engine_scope::EngineScope::current(cx).runner;
    let run = HostedRun::from_env();
    let executor = cx.background_executor().clone();
    let local_state = repo
        .state()
        .map(|state| state.read(crate::read_modes::read_pick_state));
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            return Ok(json!({ "message": "no shared state: nothing to give back" }));
        };
        let kind = ask
            .kind
            .clone()
            .or_else(|| kind_of_engine(remote.engine.as_str()))
            .with_context(|| format!("{} is not a hosted engine; name --kind", remote.engine))?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let local_state = match local_state {
            Some(Ok(read)) => Some(read.state),
            Some(Err(error)) => {
                log::warn!("github give-back: the lanes' state: {error:#}");
                None
            }
            None => None,
        };
        let state = local_state.clone().unwrap_or_default();
        let held = crate::remote_claims::lane_holding(remote.state.as_ref(), &remote.engine, &lane)
            .await
            .map_err(|error| error.to_string())
            .map(|held| {
                held.map(|(task, claim)| {
                    let succeeded = state
                        .owners
                        .get(&task)
                        .is_some_and(|owner| owner.state == bongos_lanes_model::OwnerState::Done);
                    let this_run =
                        runner.is_none() || run.is_none() || claim.run.as_ref() == run.as_ref();
                    Held {
                        task: task.0,
                        usage_ends: claim.note.as_ref().map_or(0, |note| note.usage_ends),
                        run: claim.run,
                        this_run,
                        succeeded,
                    }
                })
            });
        let local: Vec<String> = state
            .lanes
            .get(&lane)
            .and_then(|record| record.job.as_ref())
            .and_then(|job| match &job.subject {
                bongos_lanes_model::RunSubject::Task(task) => Some(task.0.clone()),
                bongos_lanes_model::RunSubject::Other(_) => None,
            })
            .into_iter()
            .collect();
        // The run of the lane's own job: its record's directory holds its documents view.
        let local_run: Option<String> = state
            .lanes
            .get(&lane)
            .and_then(|record| record.job.as_ref())
            .map(|job| job.run_id.clone());
        // The leaf the lane works ahead of its parent, if any: its branch is pushed and its
        // record released as a task claim is.
        let ahead =
            crate::remote_claims::lane_holding_ahead(remote.state.as_ref(), &remote.engine, &lane)
                .await
                .map_err(|error| error.to_string())
                .map(|ahead| {
                    ahead.map(|(leaf, claim)| {
                        let this_run =
                            runner.is_none() || run.is_none() || claim.run.as_ref() == run.as_ref();
                        Held {
                            task: leaf.0,
                            run: claim.run,
                            this_run,
                            succeeded: false,
                            usage_ends: 0,
                        }
                    })
                });
        let mut tasks = local.clone();
        if let Ok(Some(held)) = &held {
            tasks.push(held.task.clone());
        }
        if let Ok(Some(ahead)) = &ahead
            && !tasks.contains(&ahead.task)
        {
            tasks.push(ahead.task.clone());
        }
        let settings = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default();
        let project = repo.location().id.clone();
        let (targets, kept) = cx.update(|cx| {
            let mut targets = BTreeMap::new();
            let mut kept = BTreeMap::new();
            // The graph only confirms a done owner: finished work whose owner is done is
            // released marked done (left to merge); with no owner nothing is marked.
            let graph = bongos_work_engine::WorkStore::global(cx)
                .and_then(|store| store.read(cx).snapshot())
                .and_then(|tree| {
                    bongos_lanes_model::from_work_tree(
                        &tree,
                        &project,
                        &crate::host::live_facts(&tree, cx),
                    )
                });
            for task in &tasks {
                let id = bongos_lanes_model::TaskId::new(task.clone());
                if let Some(owner_kept) = crate::remote_claims::KeptState::at_release(
                    state.owners.get(&id),
                    graph.as_ref(),
                    &id,
                ) {
                    kept.insert(task.clone(), owner_kept);
                }
                let Some((target, branch)) =
                    bongos_work_engine::branch_sync::task_target(task, true, cx)
                else {
                    continue;
                };
                let is_local = local.contains(task);
                let work = is_local
                    .then(|| crate::job_trees::job_work(&lane, cx))
                    .flatten();
                let run_dir = local_run.as_deref().filter(|_| is_local).and_then(|run| {
                    let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
                    let dir = engine.lifecycle().run_dir(run)?.to_path_buf();
                    Some(dir)
                });
                let guard = match (&work, local_run.as_deref()) {
                    (Some(_), Some(run)) => {
                        crate::dispatch_job::give_back_guard(run, run_dir.as_deref())
                    }
                    (Some(_), None) => {
                        log::warn!(
                            "github: a give-back of the lane's job has no run; its snapshot \
                             guards no documents"
                        );
                        crate::dispatch_job::snapshot_guard_of(None)
                    }
                    (None, _) => crate::dispatch_job::snapshot_guard_of(run_dir.as_deref()),
                };
                let base = bongos_work_engine::branch_sync::task_default_branch(task, cx);
                targets.insert(
                    task.clone(),
                    PushTarget {
                        target,
                        branch,
                        work,
                        guard,
                        base,
                    },
                );
            }
            (targets, kept)
        });
        let last_runs = cx.update(|cx| last_runs_of(&tasks, cx));
        let tests_scrub = cx.update(|cx| tests_scrub(cx));
        // Stops are filed only with self-healing on; off, no sink is even asked for.
        let sink = if settings.self_healing.enabled {
            cx.update(|cx| {
                stop_sink(
                    &project,
                    &settings.self_healing,
                    settings.approvals.unattended,
                    cx,
                )
            })
        } else {
            None
        };
        // The project's own halt and alert triggers fire on or off.
        let triggers = cx.update(|cx| stop_triggers(&project, cx));
        // The final evidence is written only with self-healing on; off, no run is even read.
        let evidence = if settings.self_healing.enabled {
            let sources = cx.update(|cx| {
                last_runs
                    .iter()
                    .filter_map(|(task, last)| {
                        evidence_source_of(&last.run, cx).map(|source| (task.clone(), source))
                    })
                    .collect()
            });
            Some(GiveBackEvidence {
                writer: process_evidence_writer(),
                healing: settings.self_healing.clone(),
                sources,
                scrub: process_scrub(),
                now: unix_now(),
                waiter: Arc::new(crate::remote_claims::ExecutorWaiter::new(executor.clone())),
            })
        } else {
            None
        };
        let repository = std::env::var("GITHUB_REPOSITORY")
            .ok()
            .and_then(|slug| RepoRef::parse(&slug));
        // Asked once here, on the app's thread; the seam reads only the answer.
        let changed_records = cx.update(|cx| changed_records_on(cx));
        let mut seams = HostGiveBack {
            changed_records,
            pushed: BTreeSet::new(),
            evidence,
            last_runs,
            tests_scrub,
            remote,
            lane,
            held,
            ahead,
            local,
            targets,
            kept,
            max_attempts: settings.timing.max_attempts,
            max_limit_ends: settings.timing.max_limit_ends,
            max_give_backs: settings.timing.max_give_backs,
            waiter: crate::remote_claims::ExecutorWaiter::new(executor),
            forge: GhForge::new(),
            call: actions_call(),
            repository: repository.clone(),
            wants_refresh: false,
            wants_dispatch: false,
            run_id: run.as_ref().map(|run| run.run_id.clone()),
            sink,
            triggers,
        };
        let request = ask.caller.map(|caller| GiveBackRequest {
            caller,
            outcome: ask.outcome,
            pause_until: ask.pause_until,
            now: unix_now(),
            no_reset_pause_minutes: settings.timing.no_reset_pause_minutes,
            max_pause_minutes: settings.timing.max_pause_minutes,
        });
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let answer = match (&request, ask.outcome) {
                (Some(request), _) => bongos_hosted::finish::give_back(&mut seams, request)
                    .map(|done| done.text())
                    .map_err(|error| error.to_string()),
                (None, JobOutcome::Ended(class)) => {
                    bongos_hosted::finish::mark_end(&mut seams, class, ask.pause_until).map(
                        |task| {
                            if task.is_some() {
                                "the end class of the claim's release is set".to_string()
                            } else {
                                "no claim to set an end class for".to_string()
                            }
                        },
                    )
                }
                (None, _) => Err("github give-back mark-end needs an end class".to_string()),
            };
            tx.send((answer, seams.wants_refresh, seams.wants_dispatch))
                .ok();
        });
        let (answer, wants_refresh, wants_dispatch) = rx
            .await
            .map_err(|_| anyhow!("the give-back ended without an answer"))?;
        let mut message = answer.map_err(|error| anyhow!(error))?;
        if wants_refresh && let Some(system) = repo.opened_authority() {
            if let Err(error) = system.refresh().await {
                message.push_str(&format!("; the refresh failed: {error:#}"));
            }
        }
        if wants_dispatch {
            match dispatch_dispatcher(repository).await {
                Ok(()) => message.push_str("; dispatched the dispatcher"),
                Err(error) => {
                    message.push_str(&format!("; the dispatcher was not dispatched: {error}"))
                }
            }
        }
        Ok(json!({ "message": message }))
    })
}

/// The decider of when this engine's lane progress is written, shared by the verb's calls.
pub(crate) type SharedWriter = std::sync::Mutex<Option<ProgressWriter>>;

/// The writer of this engine's lane progress; one engine, one lane, one writer per process.
fn process_writer() -> Arc<SharedWriter> {
    static WRITER: std::sync::OnceLock<Arc<SharedWriter>> = std::sync::OnceLock::new();
    WRITER.get_or_init(Arc::default).clone()
}

fn locked(writer: &SharedWriter) -> std::sync::MutexGuard<'_, Option<ProgressWriter>> {
    writer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The Unix time now, in seconds.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// A progress write the writer let begin. It ends with [`Self::finish`]; dropped without that (the
/// write panicked or its task was dropped) it ends as a failed write, so the writer never stays
/// `in flight` for good.
pub(crate) struct InFlight {
    writer: Arc<SharedWriter>,
    progress: Option<Progress>,
}

impl InFlight {
    /// The progress being written.
    fn progress(&self) -> Progress {
        self.progress.clone().unwrap_or_default()
    }

    fn finish(mut self, now: u64, result: &WriteResult) {
        if let Some(progress) = self.progress.take() {
            end_write(&self.writer, now, progress, result);
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if let Some(progress) = self.progress.take() {
            let result = WriteResult::Failed("the write did not finish".to_string());
            end_write(&self.writer, unix_now(), progress, &result);
        }
    }
}

fn end_write(writer: &SharedWriter, now: u64, progress: Progress, result: &WriteResult) {
    if let Some(writer) = locked(writer).as_mut() {
        writer.finish(now, progress, result);
    }
}

/// Asks `writer` at `now` what to do with `current` (the progress of the live run, `None` without
/// one) under the settings' `interval`: the write to make, or why none is made.
pub(crate) fn begin_write(
    writer: &Arc<SharedWriter>,
    interval: u32,
    now: u64,
    current: Option<&Progress>,
) -> Result<InFlight, Outcome> {
    let begin = {
        let mut guard = locked(writer);
        let decider = guard.get_or_insert_with(|| ProgressWriter::new(u64::from(interval)));
        decider.set_interval(u64::from(interval));
        decider.begin(now, current)
    };
    match begin {
        Begin::Skip(outcome) => Err(outcome),
        Begin::Write(progress) => Ok(InFlight {
            writer: writer.clone(),
            progress: Some(progress),
        }),
    }
}

/// What the store did with a progress write, as the writer counts it.
fn write_result(
    written: Result<crate::remote_claims::ProgressWrite, impl std::fmt::Display>,
) -> WriteResult {
    match written {
        Ok(crate::remote_claims::ProgressWrite::Written) => WriteResult::Written,
        Ok(crate::remote_claims::ProgressWrite::BudgetSpent) => WriteResult::BudgetSpent,
        Ok(crate::remote_claims::ProgressWrite::NoClaim) => WriteResult::NoClaim,
        Err(error) => {
            log::warn!("github: the progress write was dropped: {error}");
            WriteResult::Failed(error.to_string())
        }
    }
}

/// Runs the write `write` of the progress `flight` stands for and ends it with what it did.
pub(crate) async fn run_write<E: std::fmt::Display>(
    flight: InFlight,
    write: impl std::future::Future<Output = Result<crate::remote_claims::ProgressWrite, E>>,
) {
    let result = write_result(write.await);
    flight.finish(unix_now(), &result);
}

/// `github progress`: publishes the progress of the lane's live run, when it is due and changed
/// (see [`bongos_hosted::progress`]). The write is one swap of the engine's own lane ref made in
/// the background, and is skipped (never queued) while the write budget is spent; this answers at
/// once with what it decided, so the driver's tick never waits for the remote.
fn progress(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    let project = repo.location().id.clone();
    let local_state = repo
        .state()
        .map(|state| state.read(crate::read_modes::read_pick_state));
    let kind = payload["kind"].as_str().map(str::to_string);
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            return Ok(json!({ "message": "no shared state: no progress to publish" }));
        };
        let kind = kind
            .or_else(|| kind_of_engine(remote.engine.as_str()))
            .with_context(|| format!("{} is not a hosted engine; name --kind", remote.engine))?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let (job_run, work_ahead) = match local_state {
            Some(Ok(read)) => (
                read.state
                    .lanes
                    .get(&lane)
                    .and_then(|record| record.job.as_ref())
                    .map(|job| job.run_id.clone()),
                // The leaf the lane works ahead of its parent, for the Lanes view's marker.
                read.work_ahead
                    .values()
                    .find(|record| record.lane.as_ref() == Some(&lane))
                    .map(bongos_lanes_model::WorkAheadMark::of),
            ),
            _ => (None, None),
        };
        let observed = job_run
            .and_then(|run| cx.update(|cx| crate::hosted_progress::observe(&project, &run, cx)));
        let current = match observed {
            Some(crate::hosted_progress::Observed {
                mut input,
                branch,
                run,
            }) => {
                if let Some(branch) = branch {
                    input.branch_tip = crate::hosted_progress::branch_tip(
                        repo.git(),
                        &repo.location().repository,
                        &branch,
                    )
                    .await;
                }
                let mut progress = build_progress(&input);
                // The fans the run placed in hosted jobs, as the placement last saw them.
                progress.fans = cx.update(|cx| crate::fan_seam::fans_of(&run, cx));
                progress.work_ahead = work_ahead;
                Some(progress)
            }
            None => None,
        };
        let interval = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default()
            .timing
            .progress_seconds;
        let flight = match begin_write(&process_writer(), interval, unix_now(), current.as_ref()) {
            Ok(flight) => flight,
            Err(outcome) => return Ok(json!({ "message": outcome.text() })),
        };
        // The write runs on its own: a lost swap or a spent budget is dropped, and the next
        // tick offers the newer state.
        cx.background_spawn(async move {
            let progress = flight.progress();
            run_write(
                flight,
                crate::remote_claims::write_progress(
                    remote.state.as_ref(),
                    &remote.engine,
                    &lane,
                    &progress,
                ),
            )
            .await;
        })
        .detach();
        Ok(json!({ "message": "progress write started" }))
    })
}

/// What the scrub of an evidence record is fed: the names of the variables that hold the job's
/// secrets, the project repository, the declared code repositories and the workflow host.
/// `github prepare` sets it from the hosted plan it loads (the same settings it gives the
/// engine-only secrets from), so a tick never loads the plan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EvidenceScrubSource {
    /// The variables whose values are secrets, in no order.
    pub secret_names: BTreeSet<String>,
    /// The project repository's slug, from the checkout's `origin`; `None` without one.
    pub project_repository: Option<String>,
    /// The variable of the hosted settings whose value is the project repository's URL
    /// (`tokens.project_repository`), read when there is no `origin`.
    pub project_repository_variable: Option<String>,
    /// The code repositories of `project.toml` as `(key, url)`, in their declared order.
    pub repositories: Vec<(String, String)>,
    pub workflow_host: Option<String>,
}

impl EvidenceScrubSource {
    /// The source of `loaded`: every token of the hosted settings (the job's own token when the
    /// Actions credential is it), each code repository's tokens (every named one and the read
    /// token), and the variables the Actions
    /// API is called with; the project repository (`project_repository`, from `origin`) and the
    /// code repositories of `plan`.
    pub(crate) fn of(
        hosted: &HostedSettings,
        plan: &HostedPlan,
        project_repository: Option<&RepoRef>,
    ) -> Self {
        let tokens = &hosted.tokens;
        let mut secret_names: BTreeSet<String> =
            [GITHUB_TOKEN_ENV.to_string(), ACTIONS_API_ENV.to_string()].into();
        let named = [
            tokens.project.as_ref(),
            tokens.project_repository.as_ref(),
            tokens.wake.as_ref(),
            tokens.agent.as_ref(),
            tokens
                .actions
                .as_ref()
                .filter(|_| !tokens.actions_uses_job_token()),
        ];
        secret_names.extend(named.into_iter().flatten().cloned());
        // Every named token of each repository (`ship` as much as the default), and its read token.
        for repository in &plan.repositories {
            secret_names.extend(repository.token_secrets().into_iter().map(str::to_string));
            secret_names.extend(repository.read_token.clone());
        }
        secret_names.retain(|name| !name.is_empty());
        Self {
            secret_names,
            project_repository: project_repository.map(RepoRef::to_string),
            project_repository_variable: tokens
                .project_repository
                .clone()
                .filter(|name| !name.is_empty()),
            repositories: plan
                .repositories
                .iter()
                .map(|repository| (repository.name.clone(), repository.url.clone()))
                .collect(),
            workflow_host: hosted.workflow_host.clone(),
        }
    }

    /// The scrub of the secret values `value` gives for the names (the job's environment). The
    /// project repository is the `origin` slug, else the URL `value` gives for the project
    /// repository variable, else it goes unscrubbed.
    pub(crate) fn scrub(&self, value: impl Fn(&str) -> Option<String>) -> Scrub {
        let secrets: Vec<String> = self
            .secret_names
            .iter()
            .filter_map(|name| value(name))
            .collect();
        let project = self.project_repository.clone().or_else(|| {
            self.project_repository_variable
                .as_deref()
                .and_then(&value)
                .filter(|url| !url.trim().is_empty())
        });
        let repositories: Vec<(&str, &str)> = self
            .repositories
            .iter()
            .map(|(key, url)| (key.as_str(), url.as_str()))
            .collect();
        Scrub::for_project(
            secrets,
            project.as_deref().map(str::trim),
            &repositories,
            self.workflow_host.as_deref(),
        )
    }
}

/// The scrub source `github prepare` set in this process; `None` before it ran.
fn process_scrub_source() -> &'static std::sync::Mutex<Option<EvidenceScrubSource>> {
    static SOURCE: std::sync::OnceLock<std::sync::Mutex<Option<EvidenceScrubSource>>> =
        std::sync::OnceLock::new();
    SOURCE.get_or_init(Default::default)
}

fn set_process_scrub_source(source: EvidenceScrubSource) {
    *process_scrub_source()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(source);
}

/// Why no evidence is written before `github prepare` set the scrub source: a record is never
/// written unscrubbed.
pub(crate) const EVIDENCE_UNSCRUBBED: &str =
    "the evidence scrub is not set up (github prepare has not run): no evidence written";

/// The scrub of `source` with the values `value` gives (the job's environment); refused while
/// there is no source, so no record is ever built without the job's secrets to scrub.
pub(crate) fn scrub_of(
    source: Option<&EvidenceScrubSource>,
    value: impl Fn(&str) -> Option<String>,
) -> Result<Scrub, String> {
    source
        .map(|source| source.scrub(value))
        .ok_or_else(|| EVIDENCE_UNSCRUBBED.to_string())
}

/// The scrub of this process's job: its source, with the values of the job's environment.
pub(crate) fn process_scrub() -> Result<Scrub, String> {
    scrub_of(
        process_scrub_source()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref(),
        |name| std::env::var(name).ok(),
    )
}

/// The run an evidence record is written of, as the engine holds it: its facts and where its
/// `run.toml` and the current attempt's `events.jsonl` are.
pub(crate) struct EvidenceSource {
    pub task: String,
    pub last: LastRunRead,
    pub run_toml: Option<std::path::PathBuf>,
    pub events: Option<std::path::PathBuf>,
    /// Whether the record lists the run's failing tests (`github_lanes.run_reporting`).
    pub run_reporting: bool,
}

/// The source of the run `run` in the engine's lifecycle; `None` when the engine does not know it.
fn evidence_source_of(run: &str, cx: &App) -> Option<EvidenceSource> {
    let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
    let lifecycle = engine.lifecycle();
    let record = lifecycle.record(run)?;
    let state = lifecycle.state(run)?;
    Some(EvidenceSource {
        task: record.subject.task_id().unwrap_or_default().to_string(),
        last: LastRunRead {
            run: run.to_string(),
            workflow: record.workflow.clone(),
            state,
        },
        run_toml: lifecycle
            .run_dir(run)
            .map(|dir| dir.join(bongos_workflow::lifecycle::RUN_FILE)),
        events: lifecycle
            .current_attempt_dir(run)
            .map(|dir| dir.join(bongos_workflow::runtime::EVENTS_FILE)),
        run_reporting: run_reporting(cx),
    })
}

/// The plain facts of `source`'s run, read now: its failure (of its end, or of a step it is held
/// on) and blocked stop item, the text of its `run.toml`, the lines of its events and, with
/// `github_lanes.run_reporting` on, the failing tests of its checks nodes. A file that cannot be
/// read is empty.
pub(crate) fn evidence_input(source: &EvidenceSource) -> EvidenceInput {
    let state = &source.last.state;
    let failure = match &state.ended {
        Some((bongos_workflow_model::record::EndState::Failed, failure)) => failure.as_ref(),
        _ => None,
    }
    .or_else(|| state.held.values().next());
    let read = |path: &Option<std::path::PathBuf>| {
        path.as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default()
    };
    EvidenceInput {
        run: source.last.run.clone(),
        workflow: source.last.workflow.clone(),
        task: source.task.clone(),
        reason: failure.map_or(String::new(), |failure| failure.reason.label().to_string()),
        class: failure.map_or(String::new(), |failure| failure.class.label().to_string()),
        failed_node: failure
            .and_then(|failure| failure.node.as_ref())
            .map_or(String::new(), ToString::to_string),
        stop_item: state
            .blocked
            .values()
            .next()
            .map_or(String::new(), |item| item.id.clone()),
        run_toml: read(&source.run_toml),
        events: read(&source.events)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect(),
        failing_tests: if source.run_reporting {
            bongos_workflow_model::failing_tests::of(state)
        } else {
            Vec::new()
        },
        created: 0,
    }
}

/// Writes `record` as `hosted/evidence-<run>` by one swap of that key alone, at the version it
/// read: a swap lost to another writer reads again and writes again (within `retry`). A record
/// that already holds `record` is left as it is. The key is written whole or not at all, so a
/// crash between writes leaves the version before.
pub(crate) async fn write_evidence(
    state: &dyn bongos_project_repo::SharedState,
    run: &str,
    record: &str,
    retry: RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
) -> WriteResult {
    let key = RecordKey::Hosted(evidence_name(run));
    let swapped = bongos_project_repo::swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let held = fresh.get(&key);
            if held.is_some_and(|held| held.body == record) {
                return bongos_project_repo::Decision::GiveUp;
            }
            bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                key: key.clone(),
                expected: held.map(|held| held.version.clone()),
                body: Some(record.to_string()),
            }])
        },
        retry,
        waiter,
    )
    .await;
    match swapped {
        Ok(_) => WriteResult::Written,
        Err(error) => {
            log::warn!("github: the evidence write was dropped: {error}");
            WriteResult::Failed(error.to_string())
        }
    }
}

/// The decider of when this engine's evidence is written, shared by the verb's ticks and the
/// give-back.
pub(crate) type SharedEvidence = std::sync::Mutex<Option<EvidenceWriter>>;

/// The evidence writer of this process; one engine, one lane, one writer.
fn process_evidence_writer() -> Arc<SharedEvidence> {
    static WRITER: std::sync::OnceLock<Arc<SharedEvidence>> = std::sync::OnceLock::new();
    WRITER.get_or_init(Arc::default).clone()
}

fn locked_evidence(writer: &SharedEvidence) -> std::sync::MutexGuard<'_, Option<EvidenceWriter>> {
    writer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the evidence tick says while self-healing is off.
pub(crate) const EVIDENCE_OFF: &str = bongos_hosted::evidence::OFF_TEXT;

/// An evidence write the writer let begin. It ends with [`Self::finish`]; dropped without that
/// (the write panicked or its task was dropped) it ends as a failed write, so the writer never
/// stays in flight for good.
pub(crate) struct EvidenceFlight {
    writer: Arc<SharedEvidence>,
    /// The run whose record is written.
    pub run: String,
    record: Option<String>,
}

impl EvidenceFlight {
    /// The record being written.
    pub(crate) fn record(&self) -> &str {
        self.record.as_deref().unwrap_or_default()
    }

    pub(crate) fn finish(mut self, result: &WriteResult) {
        if let Some(record) = self.record.take() {
            end_evidence(&self.writer, record, result);
        }
    }
}

impl Drop for EvidenceFlight {
    fn drop(&mut self) {
        if let Some(record) = self.record.take() {
            let result = WriteResult::Failed("the write did not finish".to_string());
            end_evidence(&self.writer, record, &result);
        }
    }
}

fn end_evidence(writer: &SharedEvidence, record: String, result: &WriteResult) {
    if let Some(writer) = locked_evidence(writer).as_mut() {
        writer.finish(record, result);
    }
}

/// Asks `writer` at `now` (Unix seconds, from the caller's clock) whether to write the evidence
/// of `source` (the live or just-ended run; `None` without one) under `healing`: the write to
/// make, or what was decided instead, as one line. Off, nothing is read or decided. Unforced, the
/// record is built only when a write is due; `force` (the give-back) skips the interval.
pub(crate) fn begin_evidence(
    writer: &Arc<SharedEvidence>,
    healing: &bongos_hosted_model::SelfHealing,
    now: u64,
    source: Option<&EvidenceSource>,
    scrub: &Scrub,
    force: bool,
) -> Result<EvidenceFlight, String> {
    if !healing.enabled {
        return Err(EVIDENCE_OFF.to_string());
    }
    let mut guard = locked_evidence(writer);
    let decider = guard.get_or_insert_with(|| EvidenceWriter::new(healing.evidence_every_minutes));
    decider.set_interval(healing.evidence_every_minutes);
    let Some(source) = source else {
        let skipped = decider.begin(now, None, force);
        return Err(match skipped {
            EvidenceBegin::Skip(outcome) => outcome.text(),
            EvidenceBegin::Write(_) => EvidenceOutcome::NoRun.text(),
        });
    };
    if !force && !decider.due(now) {
        let outcome = if decider.in_flight() {
            EvidenceOutcome::InFlight
        } else {
            EvidenceOutcome::NotDue
        };
        return Err(outcome.text());
    }
    let mut input = evidence_input(source);
    input.created = decider.stamp(&source.last.run, now);
    let record = build_evidence(&input, scrub, healing.evidence_max_kib);
    match decider.begin(now, Some(&record), force) {
        EvidenceBegin::Skip(outcome) => Err(outcome.text()),
        EvidenceBegin::Write(record) => Ok(EvidenceFlight {
            writer: writer.clone(),
            run: source.last.run.clone(),
            record: Some(record),
        }),
    }
}

/// How many times a forced write waits (each `retry.max_delay`, through the waiter) for a tick's
/// write still in flight to finish, before it is reported as not written.
pub(crate) const FORCED_EVIDENCE_WAITS: u32 = 30;

/// [`begin_evidence`] and, when a write begins, the write through `state`, waited for: what the
/// give-back runs on its own thread. `Ok(true)` when a record was written. Forced, a tick's write
/// still in flight is waited for (at most [`FORCED_EVIDENCE_WAITS`] waits) so the final record is
/// never skipped for it; one that does not finish is an error, never `Ok(false)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evidence_now(
    writer: &Arc<SharedEvidence>,
    healing: &bongos_hosted_model::SelfHealing,
    now: u64,
    source: Option<&EvidenceSource>,
    scrub: &Scrub,
    force: bool,
    state: &dyn bongos_project_repo::SharedState,
    retry: RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
) -> Result<bool, String> {
    if force && healing.enabled {
        let in_flight = || {
            locked_evidence(writer)
                .as_ref()
                .is_some_and(EvidenceWriter::in_flight)
        };
        let mut waits = 0;
        while in_flight() {
            if waits == FORCED_EVIDENCE_WAITS {
                return Err(EvidenceOutcome::InFlight.text());
            }
            smol::block_on(waiter.wait(retry.max_delay));
            waits += 1;
        }
    }
    let flight = match begin_evidence(writer, healing, now, source, scrub, force) {
        Ok(flight) => flight,
        // A write that began again since the wait: the final record is still not written.
        Err(text) if force && text == EvidenceOutcome::InFlight.text() => return Err(text),
        Err(_) => return Ok(false),
    };
    let result = smol::block_on(write_evidence(
        state,
        &flight.run,
        flight.record(),
        retry,
        waiter,
    ));
    flight.finish(&result);
    match result {
        WriteResult::Written => Ok(true),
        WriteResult::Failed(error) => Err(error),
        other => Err(EvidenceOutcome::from(other).text()),
    }
}

/// What the give-back writes the final evidence with, read before it runs; `None` while
/// self-healing is off, and then the give-back writes none.
pub(crate) struct GiveBackEvidence {
    pub writer: Arc<SharedEvidence>,
    pub healing: bongos_hosted_model::SelfHealing,
    /// The live or just-ended run of each task, by task.
    pub sources: BTreeMap<String, EvidenceSource>,
    /// The job's scrub; an error (and then no record is written) before `github prepare` set it.
    pub scrub: Result<Scrub, String>,
    /// When the give-back runs, in Unix seconds.
    pub now: u64,
    /// Waits between the tries of a lost swap.
    pub waiter: Arc<dyn bongos_project_repo::RetryWaiter>,
}

/// `github evidence-write`: writes the evidence record of the lane's live run, when self-healing
/// is on and a write is due and changed (see [`bongos_hosted::evidence`]). The write is one swap
/// of `hosted/evidence-<run id>` made in the background; this answers at once with what it
/// decided, so the driver's tick never waits for the remote. A failed write is dropped and
/// offered again once the interval has passed.
fn evidence_write(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let kind = payload["kind"].as_str().map(str::to_string);
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        // Off does nothing: the setting is read before the authority or the remote is.
        let healing = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default()
            .self_healing;
        if !healing.enabled {
            return Ok(json!({ "message": EVIDENCE_OFF }));
        }
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = cx.update(|cx| crate::host::remote_authority(&repo, cx))? else {
            return Ok(json!({ "message": "no shared state: no evidence to write" }));
        };
        let local_state = repo
            .state()
            .map(|state| state.read(crate::read_modes::read_pick_state));
        let scrub = match process_scrub() {
            Ok(scrub) => scrub,
            Err(text) => return Ok(json!({ "message": text })),
        };
        let kind = kind
            .or_else(|| kind_of_engine(remote.engine.as_str()))
            .with_context(|| format!("{} is not a hosted engine; name --kind", remote.engine))?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let job_run = match local_state {
            Some(Ok(read)) => read
                .state
                .lanes
                .get(&lane)
                .and_then(|record| record.job.as_ref())
                .map(|job| job.run_id.clone()),
            _ => None,
        };
        let source = job_run.and_then(|run| cx.update(|cx| evidence_source_of(&run, cx)));
        let flight = match begin_evidence(
            &process_evidence_writer(),
            &healing,
            unix_now(),
            source.as_ref(),
            &scrub,
            false,
        ) {
            Ok(flight) => flight,
            Err(text) => return Ok(json!({ "message": text })),
        };
        cx.background_spawn(async move {
            let waiter = crate::remote_claims::ExecutorWaiter::new(executor);
            let result = write_evidence(
                remote.state.as_ref(),
                &flight.run,
                flight.record(),
                remote.retry,
                &waiter,
            )
            .await;
            flight.finish(&result);
        })
        .detach();
        Ok(json!({ "message": "evidence write started" }))
    })
}

/// The answer of `github healing`: its message is `{"healing": <bool>}`.
fn healing_answer(found: bool) -> Value {
    json!({ "message": json!({ bongos_hosted::job::HEALING_KEY: found }).to_string() })
}

/// The runs of `lane` in `state`: its job's run and the newest run of the task it holds (a halted
/// lane may keep the task but no job).
fn runs_of_lane(
    state: &bongos_lanes_model::LanesState,
    lane: &bongos_lanes_model::LaneId,
    cx: &App,
) -> Vec<String> {
    let mut runs: Vec<String> = state
        .lanes
        .get(lane)
        .and_then(|record| record.job.as_ref())
        .map(|job| job.run_id.clone())
        .into_iter()
        .collect();
    if let Some(task) = state.task_of(lane) {
        let task = task.to_string();
        for last in last_runs_of(std::slice::from_ref(&task), cx).into_values() {
            if !runs.contains(&last.run) {
                runs.push(last.run);
            }
        }
    }
    runs
}

/// `github healing`: whether a heal for the run of the payload's `kind`'s lane is in flight, as
/// the healing probe ([`set_healing_probe`]) says. While self-healing is off, with no probe set or
/// with no run on the lane, the answer is no.
fn healing(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let kind = payload["kind"].as_str().map(str::to_string);
    cx.spawn(async move |cx| {
        let enabled = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default()
            .self_healing
            .enabled;
        if !enabled {
            return Ok(healing_answer(false));
        }
        let kind = kind.context("github healing names no kind")?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let read = match repo
            .state()
            .map(|state| state.read(crate::read_modes::read_pick_state))
        {
            Some(read) => read?,
            None => return Ok(healing_answer(false)),
        };
        let project = repo.location().id.clone();
        let found = cx.update(|cx| {
            let runs = runs_of_lane(&read.state, &lane, cx);
            heal_answer_found(enabled, &project, &runs, cx)
        });
        Ok(healing_answer(found))
    })
}

/// Reads `hosted/evidence-<run>` fresh from the remote: its text, or `None` when no engine
/// pushed one.
pub(crate) async fn read_evidence(
    state: &dyn bongos_project_repo::SharedState,
    run: &str,
) -> Result<Option<String>, String> {
    bongos_hosted::evidence::check_run_id(run)?;
    let key = RecordKey::Hosted(evidence_name(run));
    let fresh = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(|error| error.to_string())?;
    Ok(fresh.get(&key).map(|held| held.body.clone()))
}

/// `github evidence`: the evidence record of the payload's `run`, read fresh from the remote
/// whichever engine wrote it. The answer's message is `{"found": <bool>, "record": <text>}`.
fn evidence_read(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    let run = payload["run"].as_str().map(str::to_string);
    cx.spawn(async move |_| {
        let run = run.ok_or_else(|| anyhow!("github evidence names no run"))?;
        bongos_hosted::evidence::check_run_id(&run).map_err(|error| anyhow!(error))?;
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let remote = remote?.ok_or_else(|| anyhow!(AUTHORITY_REFUSAL))?;
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            tx.send(smol::block_on(read_evidence(remote.state.as_ref(), &run)))
                .ok();
        });
        let record = rx
            .await
            .map_err(|_| anyhow!("the evidence read ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        Ok(json!({
            "message": json!({ "found": record.is_some(), "record": record }).to_string()
        }))
    })
}

/// Reads the evidence record of `run` fresh from the remote, from a window: its text, or `None`
/// when none is recorded. Refused under local authority.
pub fn evidence_from_window(
    repo: ProjectRepo,
    run: String,
    cx: &mut App,
) -> Task<Result<Option<String>>> {
    let answer = evidence_read(repo, json!({ "run": run }), cx);
    cx.spawn(async move |_| {
        let value = answer.await?;
        let message = value["message"].as_str().unwrap_or_default();
        let parsed: Value =
            serde_json::from_str(message).context("the evidence answer did not parse")?;
        Ok(parsed["found"]
            .as_bool()
            .unwrap_or(false)
            .then(|| parsed["record"].as_str().unwrap_or_default().to_string()))
    })
}

/// Deletes `hosted/pause` at the version read and writes `hosted/pause-cleared` (the pause and
/// `acted`, who cleared it) at the version read, in one swap: the answer's text, or why nothing
/// was written. No pause is a no-op that says so.
pub(crate) async fn clear_pause_on(
    state: &dyn bongos_project_repo::SharedState,
    acted: bongos_hosted_model::acted::ActedBy,
) -> Result<String, String> {
    use bongos_hosted::dispatch::{PAUSE_CLEARED_RECORD, PAUSE_RECORD, PauseCleared, PauseRecord};
    let key = RecordKey::Hosted(PAUSE_RECORD.to_string());
    let cleared_key = RecordKey::Hosted(PAUSE_CLEARED_RECORD.to_string());
    let fresh = state
        .read_fresh(&[key.clone(), cleared_key.clone()])
        .await
        .map_err(|error| format!("the pause cannot be read: {error}"))?;
    let Some(record) = fresh.get(&key) else {
        return Ok("no pause recorded\n".to_string());
    };
    let pause = toml::from_str::<PauseRecord>(&record.body).unwrap_or_default();
    let line = acted.line();
    let cleared = toml::to_string(&PauseCleared {
        until: pause.until,
        reason: pause.reason,
        since: pause.since,
        cleared_by: acted,
    })
    .map_err(|error| format!("the pause was not cleared: {error}"))?;
    // One swap: the store applies both writes or neither.
    state
        .swap(vec![
            bongos_project_repo::RecordWrite {
                key: cleared_key.clone(),
                expected: fresh.version(&cleared_key),
                body: Some(cleared),
            },
            bongos_project_repo::RecordWrite {
                key: key.clone(),
                expected: Some(record.version.clone()),
                body: None,
            },
        ])
        .await
        .map_err(|error| match error {
            bongos_project_repo::StateError::Contention { .. } => {
                "the pause changed on the remote before it was cleared; nothing was written"
                    .to_string()
            }
            error => format!("the pause was not cleared: {error}"),
        })?;
    log::info!("github: the recorded pause was cleared {line}");
    Ok("the recorded pause is cleared\n".to_string())
}

/// Releases `task`, kept halted, on `state` as `acted` ([`crate::remote_claims::release_halted`]):
/// the answer's text, or why nothing was written.
pub(crate) async fn release_halted_on(
    state: &dyn bongos_project_repo::SharedState,
    task: &str,
    acted: bongos_hosted_model::acted::ActedBy,
) -> Result<String, String> {
    let task = bongos_lanes_model::TaskId::new(task.to_string());
    match crate::remote_claims::release_halted(state, &task, acted).await {
        Ok(crate::remote_claims::HaltedRelease::Released) => Ok(format!(
            "task {task} is released; a lane takes it as any released task\n"
        )),
        Ok(crate::remote_claims::HaltedRelease::Refused(why)) => Err(why),
        Err(error) => Err(format!("task {task} was not released: {error}")),
    }
}

/// Runs `write` against the remote authority of `repo` on a thread of its own, refusing under
/// local authority first: the `github release` and `github clear-pause` commands.
fn remote_write(
    repo: ProjectRepo,
    cx: &mut App,
    write: impl FnOnce(Arc<dyn bongos_project_repo::SharedState>) -> Result<String, String>
    + Send
    + 'static,
) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    cx.spawn(async move |_| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let remote = remote?.ok_or_else(|| anyhow!(AUTHORITY_REFUSAL))?;
        // A host that just started writes nothing until its first refresh reached the remote and
        // the adoption of the remote main that refresh started decided, so both are waited for.
        if let Some(system) = repo.opened_authority() {
            system
                .refresh()
                .await
                .context("refreshing the project's shared state")?;
            system.settled().await;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            tx.send(write(remote.state)).ok();
        });
        let message = rx
            .await
            .map_err(|_| anyhow!("the remote write ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        Ok(json!({ "message": message }))
    })
}

/// `github release`: releases the payload's `task`, kept halted, for a lane to take, recording
/// who released it.
fn release_task(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let Some(task) = payload["task"].as_str().map(str::to_string) else {
        return Task::ready(Err(anyhow!("github release names no task")));
    };
    release_from_window(repo, task, payload_acted(&payload, unix_now()), cx)
}

/// Releases `task`, kept halted, from a window, as `acted`: the answer's message is the text of
/// [`release_halted_on`]. Refused under local authority.
pub fn release_from_window(
    repo: ProjectRepo,
    task: String,
    acted: bongos_hosted_model::acted::ActedBy,
    cx: &mut App,
) -> Task<Result<Value>> {
    remote_write(repo, cx, move |state| {
        smol::block_on(release_halted_on(state.as_ref(), &task, acted))
    })
}

/// Who a `github clear-pause` or `github release` payload says acted, at `now`: its `actor` and
/// `reason`; a payload without them (an older command line) is the command line, with no reason.
pub(crate) fn payload_acted(payload: &Value, now: u64) -> bongos_hosted_model::acted::ActedBy {
    let actor = serde_json::from_value(payload["actor"].clone())
        .unwrap_or(bongos_hosted_model::acted::Actor::CommandLine);
    bongos_hosted_model::acted::ActedBy {
        actor,
        at: now,
        reason: payload["reason"].as_str().unwrap_or_default().to_string(),
    }
}

/// `github clear-pause`: deletes the recorded pause of the hosted lanes, recording who cleared it.
fn clear_pause(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    clear_pause_from_window(repo, payload_acted(&payload, unix_now()), cx)
}

/// Clears the recorded pause of the hosted lanes from a window, as `acted`: the answer's message
/// is the text of [`clear_pause_on`]. Refused under local authority.
pub fn clear_pause_from_window(
    repo: ProjectRepo,
    acted: bongos_hosted_model::acted::ActedBy,
    cx: &mut App,
) -> Task<Result<Value>> {
    remote_write(repo, cx, move |state| {
        smol::block_on(clear_pause_on(state.as_ref(), acted))
    })
}

/// Whether a run with `state` is live: the engine holds it and it has not ended, as
/// `run_failure` reads the state. A run the engine does not know (`None`) is not live.
pub(crate) fn state_is_live(state: Option<&bongos_workflow_model::record::RunState>) -> bool {
    state.is_some_and(|state| state.ended.is_none())
}

/// Whether the engine holds run `run` and it has not ended.
pub fn run_is_live(run: &str, cx: &App) -> bool {
    let Some(engine) = cx.try_global::<bongos_workflow::WorkflowEngine>() else {
        return false;
    };
    let state = engine.lifecycle().state(run);
    state_is_live(state.as_ref())
}

/// The answer of `github run-live`: the message is `{"live": <bool>}`.
fn run_live_answer(run: &str, cx: &App) -> Value {
    json!({ "message": json!({ "live": run_is_live(run, cx) }).to_string() })
}

/// `github cancel-check`: whether `hosted/cancel-<run id>` of this job's hosted run exists, read
/// fresh from the remote. The answer's message is `{"cancel": <bool>}`. When it exists, the fans
/// this job placed are ended too ([`crate::fan_seam::FanSeam::cancel_all_now`]); what of that
/// failed is logged and tried again by the next check.
fn cancel_check(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    let run = HostedRun::from_env();
    let seam = crate::fan_seam::installed(cx);
    cx.spawn(async move |_| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            return Ok(json!({ "message": json!({ "cancel": false }).to_string() }));
        };
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let found = cancel_requested(run.as_ref(), |name| {
                let key = RecordKey::Hosted(name.to_string());
                smol::block_on(remote.state.read_fresh(std::slice::from_ref(&key)))
                    .map(|fresh| fresh.get(&key).is_some())
                    .map_err(|error| error.to_string())
            });
            tx.send(found).ok();
        });
        let found = rx
            .await
            .map_err(|_| anyhow!("the cancel read ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        if found && let Some(seam) = seam {
            let (tx, rx) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                tx.send(seam.cancel_all_now()).ok();
            });
            for problem in rx.await.unwrap_or_default() {
                log::warn!("github: a placed fan-out was not ended yet: {problem}");
            }
        }
        Ok(json!({ "message": json!({ "cancel": found }).to_string() }))
    })
}

/// `github firing`: claims the firing record `hosted/firing-<id>` of the payload's `firing` by a
/// swap for this job's engine and run. The answer's message is `{"claimed": <bool>, "trigger":
/// <name or null>, "inputs": <the firing's stored inputs>, "why": <text or null>}`; a claim another job won (or a record already gone) is
/// an answer, not an error. The caller fires the trigger when it holds the claim.
fn claim_firing_verb(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    let run = HostedRun::from_env();
    let id = payload["firing"].as_str().map(str::to_string);
    cx.spawn(async move |_| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let id = id.ok_or_else(|| anyhow!("github firing names no firing"))?;
        let remote = remote?.ok_or_else(|| anyhow!(AUTHORITY_REFUSAL))?;
        // The claim is the job's first write, made before its lanes start: a host that just
        // started takes no write until its first refresh reached the remote and the adoption of
        // the remote main that refresh started decided, so both are waited for here.
        if let Some(system) = repo.opened_authority() {
            system
                .refresh()
                .await
                .context("refreshing the project's shared state")?;
            system.settled().await;
        }
        let claimant = bongos_hosted::triggers::FiringClaim {
            engine: remote.engine.as_str().to_string(),
            run_id: run.map(|run| run.run_id).unwrap_or_default(),
        };
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let store = PassState {
                state: remote.state,
                code: None,
            };
            tx.send(bongos_hosted::triggers::claim_firing(&store, &id, claimant))
                .ok();
        });
        let claimed = rx
            .await
            .map_err(|_| anyhow!("the firing claim ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        let message = match claimed {
            Ok(record) => json!({
                "claimed": true,
                "trigger": record.trigger,
                "inputs": record.inputs,
                "why": null,
            }),
            Err(why) => json!({ "claimed": false, "trigger": null, "why": format!("{why:?}") }),
        };
        Ok(json!({ "message": message.to_string() }))
    })
}

/// The unit the pass planned for this job's slot, as a job under the job budget takes it. With the
/// budget off nothing is read and the plan is ignored. A record that cannot be read gives no pick.
pub(crate) fn pick_under_budget(
    budget: bool,
    store: &dyn PassStore,
    engine: &str,
) -> Option<String> {
    budget
        .then(|| bongos_hosted::dispatch::planned_pick_of(store, engine))
        .flatten()
}

/// `github planned-pick`: reads the pick of this job's start in the pass record (`hosted/pass`,
/// read fresh from the remote) and hands it to the lane before its start, to the pick and every
/// pick extension ([`crate::PlannedPick`]). The answer's message is `{"pick": <id or null>}`;
/// every failure, a missing record and the job budget being off answer no pick, which leaves the
/// lane taking work as it did before.
fn planned_pick(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
    let budget = job_budget(cx);
    let remote = if budget {
        crate::host::remote_authority(&repo, cx).ok().flatten()
    } else {
        None
    };
    cx.spawn(async move |cx| {
        let pick = match remote {
            Some(remote) => {
                let engine = remote.engine.as_str().to_string();
                let (tx, rx) = futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let store = PassState {
                        state: remote.state,
                        code: None,
                    };
                    tx.send(pick_under_budget(true, &store, &engine)).ok();
                });
                rx.await.ok().flatten()
            }
            None => None,
        };
        cx.update(|cx| crate::PlannedPick::set(pick.clone(), cx));
        Ok(json!({ "message": json!({ "pick": pick }).to_string() }))
    })
}

/// Dispatches the dispatcher workflow on the default branch of the repository the workflows run
/// in, so its next pass does not wait for the timer.
async fn dispatch_dispatcher(repository: Option<RepoRef>) -> Result<(), String> {
    let repository =
        repository.ok_or_else(|| "the repository the workflows run in is not known".to_string())?;
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let forge = GhForge::new();
        let call = actions_call();
        let git_ref = match std::env::var(DEFAULT_BRANCH_ENV) {
            Ok(branch) if !branch.is_empty() => Ok(branch),
            _ => forge
                .repo_view(&call, &repository)
                .map(|info| info.default_branch)
                .map_err(|error| error.to_string()),
        };
        let file = bongos_hosted_model::generate::DISPATCH_FILE
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        let result = git_ref.and_then(|git_ref| {
            forge
                .workflow_dispatch(&call, &repository, &file, &git_ref, &[])
                .map_err(|error| error.to_string())
        });
        tx.send(result).ok();
    });
    rx.await
        .map_err(|_| "the dispatch ended without an answer".to_string())?
}

/// The shared state of the remote authority as the dispatcher pass uses it, and the refs of the
/// declared code repositories (for the fans step). Each call blocks the pass's own thread on the
/// store's task.
pub(crate) struct PassState {
    pub(crate) state: std::sync::Arc<dyn bongos_project_repo::SharedState>,
    /// The code repositories whose refs the pass may delete; `None` deletes none.
    pub(crate) code: Option<CodeRefs>,
}

/// The declared code repositories as the fans step reaches their refs: by `git ls-remote` and
/// `git push` through `SafeGit`, each with its token from this process's environment.
#[derive(Clone)]
pub(crate) struct CodeRefs {
    pub(crate) repositories: Vec<Repository>,
    pub(crate) state_dir: std::path::PathBuf,
    /// The headless binary, the credential helper git asks for each token.
    pub(crate) headless: std::path::PathBuf,
}

impl PassState {
    fn code_repository(&self, name: &str) -> Result<(&CodeRefs, &Repository), String> {
        let code = self
            .code
            .as_ref()
            .ok_or_else(|| "this pass reaches no code repository".to_string())?;
        let repository = code
            .repositories
            .iter()
            .find(|repository| repository.name == name)
            .ok_or_else(|| format!("the code repository {name} is not declared"))?;
        Ok((code, repository))
    }
}

impl bongos_hosted::fan_pass::FanRefs for PassState {
    fn list_refs(&self, repository: &str, prefix: &str) -> Result<Vec<String>, String> {
        let (code, repository) = self.code_repository(repository)?;
        smol::block_on(checkouts::list_remote_refs(
            &code.state_dir,
            &code.headless,
            repository,
            prefix,
        ))
        .map_err(|error| error.to_string())
    }

    fn delete_ref(&self, repository: &str, ref_name: &str) -> Result<(), String> {
        let (code, repository) = self.code_repository(repository)?;
        smol::block_on(checkouts::delete_remote_ref(
            &code.state_dir,
            &code.headless,
            repository,
            ref_name,
        ))
        .map_err(|error| error.to_string())
    }
}

impl PassStore for PassState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        let fresh = smol::block_on(self.state.read_fresh(keys)).map_err(|e| format!("{e:#}"))?;
        Ok(records_of(fresh))
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        let keys =
            smol::block_on(self.state.list(RecordKind::Hosted)).map_err(|e| format!("{e:#}"))?;
        Ok(keys
            .into_iter()
            .filter_map(|key| match key {
                RecordKey::Hosted(name) => Some(name),
                _ => None,
            })
            .collect())
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        let writes = keys
            .into_iter()
            .map(|(key, version)| bongos_project_repo::RecordWrite {
                key,
                expected: Some(version),
                body: None,
            })
            .collect();
        smol::block_on(self.state.swap(writes))
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        let writes = writes
            .into_iter()
            .map(|write| bongos_project_repo::RecordWrite {
                key: write.key,
                expected: write.expected,
                body: Some(write.body),
            })
            .collect();
        smol::block_on(self.state.swap(writes))
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

/// The fan-out driver's store is the pass's: the same reads, swaps and deletes of `hosted/`
/// records, each blocking the worker's thread.
impl bongos_hosted::fan::FanStore for PassState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        PassStore::read_fresh(self, keys)
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        PassStore::swap(self, writes)
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        PassStore::delete(self, keys)
    }
}

fn records_of(fresh: bongos_project_repo::Fresh) -> Records {
    fresh
        .records
        .into_iter()
        .map(|(key, record)| {
            (
                key,
                Stored {
                    version: record.version,
                    body: record.body,
                },
            )
        })
        .collect()
}

fn write_error(error: bongos_project_repo::StateError) -> WriteError {
    match error {
        bongos_project_repo::StateError::Contention { .. } => WriteError::Lost(error.to_string()),
        error => WriteError::Remote(error.to_string()),
    }
}

/// The health step's seams over the remote authority: the shared state, its locks, and the code
/// remote of each task (read by git alone). Each call blocks the pass's own thread.
pub(crate) struct HostHealth {
    pub(crate) state: std::sync::Arc<dyn bongos_project_repo::SharedState>,
    pub(crate) locks: Option<std::sync::Arc<dyn bongos_project_repo::SharedLocks>>,
    /// Where each task's branch syncs, by task id.
    pub(crate) targets: BTreeMap<String, (bongos_work_engine::branch_sync::SyncTarget, String)>,
    pub(crate) project: String,
    /// The hosted setting `approvals.unattended`, which decides which stops only a person can answer.
    pub(crate) unattended_approvals: bool,
    /// The user setting `github_lanes.run_reporting`: a run at the job time limit is one stop,
    /// whichever step sees it first.
    pub(crate) run_reporting: bool,
    /// The sink the step's stops are filed through; `None` while self-healing is off or no sink
    /// can be made, and then no stop is filed.
    pub(crate) sink: Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
    /// How a release of a held record retries a lost swap, and the executor it waits on.
    pub(crate) retry: RetryPolicy,
    pub(crate) executor: gpui::BackgroundExecutor,
    /// The project's halt and alert triggers, fired for a halt whether or not self-healing is on.
    pub(crate) triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
    /// Gives back a queue item whose hosted run was lost; `None` when no give-back is set, and
    /// then no item is given back.
    pub(crate) item_give_back: Option<Box<dyn ItemGiveBack>>,
}

/// The items of a fix queue's record `body` that ended (`Done` or `Closed`), each named
/// `<queue>#<seq>` with the evidence records its stops name, less any that an item of the queue
/// that has not ended also names (that evidence is still in use, so it is never deleted).
pub(crate) fn ended_items_of(body: &str) -> Result<Vec<bongos_hosted::health::EndedItem>, String> {
    let (ended, in_use) = split_items(body).map_err(|error| error.message().to_string())?;
    Ok(ended
        .iter()
        .map(|item| bongos_hosted::health::EndedItem {
            name: bongos_pools_model::links::item_name(item),
            evidence: evidence_of(item)
                .into_iter()
                .filter(|path| !in_use.contains(path))
                .collect(),
        })
        .collect())
}

/// The evidence records the stops of `item` name.
fn evidence_of(item: &bongos_pools_model::Item) -> Vec<String> {
    item.healing
        .iter()
        .flat_map(|healing| &healing.stops)
        .filter_map(|stop| stop.evidence.clone())
        .collect()
}

/// The items of a fix queue's record `body` that ended (`Done` or `Closed`), and the evidence
/// records the others (open, claimed or exhausted) name.
fn split_items(
    body: &str,
) -> Result<(Vec<bongos_pools_model::Item>, BTreeSet<String>), toml::de::Error> {
    use bongos_pools_model::ItemState;
    let view = toml::from_str::<QueueView>(body)?;
    let (ended, open): (Vec<_>, Vec<_>) = view
        .items
        .into_iter()
        .map(|entry| entry.item)
        .partition(|item| matches!(item.state, ItemState::Done | ItemState::Closed));
    let in_use = open.iter().flat_map(evidence_of).collect();
    Ok((ended, in_use))
}

/// The evidence records of a fix queue's record `body` that an item that has not ended names.
pub(crate) fn live_evidence_of(body: &str) -> Option<BTreeSet<String>> {
    split_items(body).ok().map(|(_, in_use)| in_use)
}

/// Every item of a fix queue's record `body`, as the needs of the alert sync read them: named
/// `<queue>#<seq>` as [`ended_items_of`] names them, with its state, repair depth (1 for a first
/// repair), whether only a person may take it, the tasks it holds, its last failure's reason
/// (else why it ended), the reason of the stop it was filed for (its `reason` field), how many
/// stops it gathered and, while it is claimed, when its claim began.
#[cfg(test)]
pub(crate) fn fix_items_of(body: &str) -> Result<Vec<bongos_hosted::alert_needs::FixItem>, String> {
    fix_items_with(body, None).map_err(|error| error.message().to_string())
}

/// [`fix_items_of`], with each item's retry words (in UTC) and parked flag read from the queue
/// record when `retry_rounds` (the settings' rounds, while retries are on) is given.
pub(crate) fn fix_items_with(
    body: &str,
    retry_rounds: Option<u32>,
) -> Result<Vec<bongos_hosted::alert_needs::FixItem>, toml::de::Error> {
    use bongos_hosted::alert_needs::FixItem;
    use bongos_pools_model::{ItemState, LinkKind};
    let view = toml::from_str::<QueueView>(body)?;
    let names: std::collections::HashMap<String, String> = view
        .items
        .iter()
        .map(|entry| {
            (
                entry.item.id.clone(),
                bongos_pools_model::links::item_name(&entry.item),
            )
        })
        .collect();
    Ok(view
        .items
        .into_iter()
        .map(|entry| {
            let item = entry.item;
            let healing = item.healing.clone().unwrap_or_default();
            let claimed_at = item
                .claim
                .as_ref()
                .filter(|_| item.state == ItemState::Claimed)
                .and_then(|claim| chrono::DateTime::parse_from_rfc3339(&claim.since).ok())
                .and_then(|at| u64::try_from(at.timestamp()).ok());
            let retry = retry_rounds.and_then(|rounds| item.retry_text(&chrono::Utc, rounds));
            let parked = retry_rounds.is_some()
                && item.state == ItemState::Exhausted
                && matches!(
                    item.healing
                        .as_ref()
                        .and_then(|healing| healing.retry.as_ref()),
                    Some(bongos_pools_model::retry::Retry {
                        reason: bongos_pools_model::retry::ExhaustReason::Diagnosis { .. },
                        ..
                    })
                );
            FixItem {
                claimed_at,
                retry,
                parked,
                subject: healing
                    .subject
                    .as_ref()
                    .map(|id| names.get(id).cloned().unwrap_or_else(|| id.clone())),
                name: bongos_pools_model::links::item_name(&item),
                state: item.state,
                depth: healing.depth.max(1),
                person: healing.person.is_some(),
                before_tasks: item
                    .before
                    .iter()
                    .filter(|link| link.kind == LinkKind::Task)
                    .map(|link| link.id.clone())
                    .collect(),
                reason: item
                    .failures
                    .last()
                    .map(|failure| failure.reason.clone())
                    .or_else(|| item.ended.as_ref().map(|ended| ended.why.clone()))
                    .unwrap_or_default(),
                stop_reason: item.fields.get("reason").cloned().unwrap_or_default(),
                stops: healing.count.max(healing.stops.len() as u32),
                run: item.fields.get("run").cloned(),
                run_name: item.fields.get("run_name").cloned(),
            }
        })
        .collect())
}

/// Reads `keys` from the remote itself, blocking the calling thread.
fn read_fresh_blocking(
    state: &dyn bongos_project_repo::SharedState,
    keys: &[RecordKey],
) -> Result<Records, String> {
    smol::block_on(state.read_fresh(keys))
        .map(records_of)
        .map_err(|error| format!("{error:#}"))
}

/// Writes `key` expecting it absent, blocking the calling thread; `Ok(false)` when it is there.
fn create_blocking(
    state: &dyn bongos_project_repo::SharedState,
    key: &RecordKey,
    body: &str,
) -> Result<bool, String> {
    match smol::block_on(state.swap(vec![bongos_project_repo::RecordWrite {
        key: key.clone(),
        expected: None,
        body: Some(body.to_string()),
    }])) {
        Ok(_) => Ok(true),
        Err(bongos_project_repo::StateError::Contention { .. }) => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

/// The watchers step's seams over the remote authority: the shared state, and the declarations
/// and thresholds read at the commit the pass reads.
pub(crate) struct HostWatch {
    pub(crate) state: Arc<dyn bongos_project_repo::SharedState>,
    pub(crate) project: String,
    pub(crate) rules: PassWatchRules,
    /// The project's halt and alert triggers, fired for a watcher's line whether or not
    /// self-healing is on.
    pub(crate) triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
}

impl WatchSeams for HostWatch {
    fn fire_stop_triggers(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.triggers.fire(facts)
    }

    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String> {
        read_fresh_blocking(&*self.state, keys)
    }

    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String> {
        create_blocking(&*self.state, key, body)
    }

    fn project(&self) -> String {
        self.project.clone()
    }

    fn declarations(&mut self) -> Result<Vec<Declaration>, String> {
        self.rules.declarations.clone()
    }

    fn thresholds(&self) -> Thresholds {
        self.rules.thresholds.clone()
    }
}

impl HealthSeams for HostHealth {
    fn fire_stop_triggers(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.triggers.fire(facts)
    }

    fn person_must_act(&self, facts: &bongos_hosted_model::healing::StopFacts) -> bool {
        facts.person_must_act(self.unattended_approvals).is_some()
    }

    fn reports_time_limits(&self) -> bool {
        self.run_reporting
    }

    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String> {
        read_fresh_blocking(&*self.state, keys)
    }

    fn cede(&mut self, writes: Vec<CedeWrite>) -> Result<(), WriteError> {
        let writes = writes
            .into_iter()
            .map(|write| bongos_project_repo::RecordWrite {
                key: write.key,
                expected: Some(write.expected),
                body: write.body,
            })
            .collect();
        smol::block_on(self.state.cede(writes))
            .map(drop)
            .map_err(write_error)
    }

    fn delete(&mut self, key: &RecordKey, version: &str) -> Result<(), WriteError> {
        smol::block_on(self.state.swap(vec![bongos_project_repo::RecordWrite {
            key: key.clone(),
            expected: Some(version.to_string()),
            body: None,
        }]))
        .map(drop)
        .map_err(write_error)
    }

    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String> {
        create_blocking(&*self.state, key, body)
    }

    fn rewrite(&mut self, key: &RecordKey, version: &str, body: &str) -> Result<(), WriteError> {
        smol::block_on(self.state.swap(vec![bongos_project_repo::RecordWrite {
            key: key.clone(),
            expected: Some(version.to_string()),
            body: Some(body.to_string()),
        }]))
        .map(drop)
        .map_err(write_error)
    }

    fn files_stops(&self) -> bool {
        self.sink.is_some()
    }

    fn file_stop(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<bongos_hosted_model::healing::Filed, String> {
        match self.sink.as_mut() {
            Some(sink) => sink.file(facts),
            None => Err("no stop sink".to_string()),
        }
    }

    fn ended_items(
        &mut self,
        _queue: &str,
        body: &str,
    ) -> Result<Vec<bongos_hosted::health::EndedItem>, String> {
        ended_items_of(body)
    }

    fn live_evidence(&mut self, _queue: &str, body: &str) -> Option<BTreeSet<String>> {
        live_evidence_of(body)
    }

    fn release_held(&mut self, task: &str, item: &str) -> Result<bool, String> {
        let waiter = crate::remote_claims::ExecutorWaiter::new(self.executor.clone());
        smol::block_on(crate::remote_claims::release_held(
            &*self.state,
            &bongos_lanes_model::TaskId::new(task.to_string()),
            item,
            self.retry,
            &waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn give_back_item(
        &mut self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
    ) -> Result<bool, WriteError> {
        match self.item_give_back.as_mut() {
            Some(give_back) => give_back.give_back(queue, seq, holder, run_id, why),
            None => Err(WriteError::Remote("no queue writer".to_string())),
        }
    }

    fn retry_sweep(&mut self, now: u64) -> Result<Vec<String>, WriteError> {
        match self.item_give_back.as_mut() {
            Some(give_back) => give_back.retry_sweep(now),
            None => Ok(Vec::new()),
        }
    }

    fn expired_locks(
        &mut self,
    ) -> Result<Vec<(String, bongos_project_repo_model::authority::LockRecord)>, String> {
        match &self.locks {
            Some(locks) => smol::block_on(locks.expired()).map_err(|error| error.to_string()),
            None => Ok(Vec::new()),
        }
    }

    fn listed_locks(
        &mut self,
    ) -> Result<Vec<(String, bongos_project_repo_model::authority::LockRecord)>, WriteError> {
        match &self.locks {
            Some(locks) => smol::block_on(locks.list()).map_err(write_error),
            None => Ok(Vec::new()),
        }
    }

    fn break_lock(
        &mut self,
        name: &str,
        seen: &bongos_project_repo_model::authority::LockRecord,
    ) -> Result<(), WriteError> {
        let Some(locks) = &self.locks else {
            return Err(WriteError::Remote("this authority has no locks".into()));
        };
        smol::block_on(locks.break_lock(name, seen)).map_err(write_error)
    }

    fn tree(&mut self, task: &str) -> Option<String> {
        let (target, branch) = self.targets.get(task)?;
        smol::block_on(bongos_work_engine::branch_sync::given_back_tree(
            target, task, branch,
        ))
        .inspect_err(|error| log::warn!("github dispatch: the given-back tree of {task}: {error}"))
        .ok()
        .flatten()
    }

    fn project(&self) -> String {
        self.project.clone()
    }
}

/// The merged pull requests step of the pass: the pull requests of the tasks' results, read from
/// the provider. What it found is written after the pass, through the work store.
struct HostMerged {
    /// Whether `github_lanes.enabled` is on.
    enabled: bool,
    watched: Vec<pr_watch::WatchedPr>,
    found: Arc<std::sync::Mutex<Vec<pr_watch::Verdict>>>,
}

impl HostMerged {
    fn read(&mut self, input: &SeamInput) -> SeamReport {
        let mut report = SeamReport::default();
        // `--report` changes nothing, and each pass is its own process: it is due every time.
        if input.report_only || !self.enabled || self.watched.is_empty() {
            return report;
        }
        let verdicts = pr_watch::poll(&self.watched, input.forge, input.call);
        for verdict in &verdicts {
            let state = match verdict.state {
                bongos_work_model::ResultState::Merged => "merged",
                _ => "closed",
            };
            report.notes.push(format!(
                "pull request of task {} is {state}: {}",
                verdict.task, verdict.url
            ));
        }
        self.found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(verdicts);
        report
    }
}

/// The seams of the dispatcher pass: the health step, the fans step, the watchers, the merged
/// pull requests and the triggers.
struct HostSeams {
    health: HostHealth,
    /// The fans step's records and code repository refs.
    fans: PassState,
    /// The watchers step, when the supervision crate gave its rules.
    watch: Option<HostWatch>,
    merged: HostMerged,
    /// The trigger step, when the pools crate gave one.
    triggers: Option<PassTriggers>,
    /// The dead-hold step, when the pools crate gave one.
    holds: Option<Box<dyn PassHolds>>,
    /// The job budget (`github_lanes.job_budget`): off, the dead-hold step never runs.
    budget: bool,
    /// The warm step's view of the code repositories; `None` when the plan has no warm profile.
    warm: Option<HostWarm>,
    /// The changed-file records the pass's plan found stale ([`HostedQueues::stale_changed`]).
    stale_changed: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// What the waiting fixes wait on ([`HostedQueues::waits`]).
    fix_waits: Arc<std::sync::Mutex<Vec<String>>>,
}

/// The warm step's view of the code repositories in a dispatcher pass: the tip of a repository's
/// default branch by `git ls-remote` ([`checkouts::remote_head`]), and its key files' blob shas
/// through the provider's contents (a key folder through its tree), each with the repository's
/// own token, never the Actions credential.
pub(crate) struct HostWarm {
    pub(crate) profiles: Vec<bongos_hosted_model::plan::PlanWarm>,
    pub(crate) caches: Vec<bongos_hosted_model::plan::PlanCache>,
    pub(crate) code: CodeRefs,
    /// The GitHub repository of each code repository whose URL names one, by name.
    pub(crate) slugs: BTreeMap<String, RepoRef>,
    pub(crate) forge: Arc<dyn bongos_forge::Forge>,
    /// The value of a token variable, `None` when it is not set.
    pub(crate) token: Box<dyn Fn(&str) -> Option<String> + Send>,
}

impl HostWarm {
    /// The warm view of `plan`, with each token read from this process's environment; `None`
    /// when the plan has no warm profile.
    pub(crate) fn of(
        plan: &HostedPlan,
        code: CodeRefs,
        forge: Arc<dyn bongos_forge::Forge>,
    ) -> Option<Self> {
        (!plan.warm.is_empty()).then(|| Self {
            profiles: plan.warm.clone(),
            caches: plan.caches.clone(),
            slugs: plan
                .repositories
                .iter()
                .filter_map(|repository| {
                    let slug = bongos_hosted_model::cache_key::github_repo(&repository.url)?;
                    Some((repository.name.clone(), slug))
                })
                .collect(),
            code,
            forge,
            token: Box::new(|name: &str| std::env::var(name).ok()),
        })
    }

    fn repository(&self, name: &str) -> Result<&Repository, String> {
        self.code
            .repositories
            .iter()
            .find(|repository| repository.name == name)
            .ok_or_else(|| format!("the code repository {name} is not declared"))
    }

    /// Whether `path` is a key folder of a keyed cache of the plan.
    fn is_key_folder(&self, path: &str) -> bool {
        self.caches
            .iter()
            .filter_map(|cache| cache.keyed.as_ref())
            .any(|keyed| keyed.key_files_in.iter().any(|folder| folder == path))
    }
}

impl bongos_hosted::warm_pass::WarmSeam for HostWarm {
    fn profiles(&self) -> &[bongos_hosted_model::plan::PlanWarm] {
        &self.profiles
    }

    fn caches(&self) -> &[bongos_hosted_model::plan::PlanCache] {
        &self.caches
    }

    fn tip(&mut self, repository: &str) -> Result<String, String> {
        let found = self.repository(repository)?;
        smol::block_on(checkouts::remote_head(
            &self.code.state_dir,
            &self.code.headless,
            found,
        ))
        .map(|(_, commit)| commit)
        .map_err(|error| error.to_string())
    }

    fn blob_shas(
        &mut self,
        repository: &str,
        commit: &str,
        paths: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        let found = self.repository(repository)?;
        let token = (self.token)(&found.token_variable)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                format!(
                    "repository token `{}` of `{}` is not set",
                    found.token_variable, found.name
                )
            })?;
        let slug = self
            .slugs
            .get(&found.name)
            .cloned()
            .ok_or_else(|| format!("`{}` is not a GitHub repository", found.name))?;
        let call = CallOptions::with_token(bongos_forge::Token::new(token));
        let mut blobs = BTreeMap::new();
        // The tree of `commit`, read at most once a pass, the first time a path needs it.
        let mut tree: Option<Vec<bongos_forge::TreeBlob>> = None;
        let forge = self.forge.clone();
        let mut from_tree = |path: &str, blobs: &mut BTreeMap<String, String>| {
            if tree.is_none() {
                tree = Some(
                    forge
                        .tree(&call, &slug, commit)
                        .map_err(|error| format!("reading the tree of {slug}: {error}"))?,
                );
            }
            // The path's own blob, or every blob under it when it is a folder; none when absent.
            let inside = format!("{}/", path.trim_end_matches('/'));
            for blob in tree.iter().flatten() {
                if blob.path == path || blob.path.starts_with(&inside) {
                    blobs.insert(blob.path.clone(), blob.sha.clone());
                }
            }
            Ok::<(), String>(())
        };
        for path in paths {
            if self.is_key_folder(path) {
                from_tree(path, &mut blobs)?;
                continue;
            }
            // The contents read wants UTF-8 text: a binary file, or a folder named as a key
            // file, fails it and is looked up in the tree instead.
            match self.forge.file_view(&call, &slug, path, commit) {
                Ok(file) => {
                    blobs.insert(path.clone(), file.sha);
                }
                Err(bongos_forge::ForgeError::NotFound) => {}
                Err(_) => from_tree(path, &mut blobs)?,
            }
        }
        Ok(blobs)
    }
}

impl PassSeams for HostSeams {
    fn pause(&mut self, duration: std::time::Duration) {
        std::thread::sleep(duration);
    }

    fn health(&mut self, input: &SeamInput) -> SeamReport {
        let report = bongos_hosted::health::give_back(&mut self.health, input);
        health_step(
            report,
            self.holds.as_deref_mut(),
            self.budget,
            &self.fans,
            input,
        )
    }

    fn fans(&mut self, input: &SeamInput) -> SeamReport {
        bongos_hosted::fan_pass::clean_up(&self.fans, &self.fans, input)
    }

    fn watchers(&mut self, input: &SeamInput) -> SeamReport {
        watchers_step(self.watch.as_mut(), input)
    }

    fn merged(&mut self, input: &SeamInput) -> SeamReport {
        self.merged.read(input)
    }

    fn triggers(&mut self, input: &SeamInput) -> SeamReport {
        let Some(triggers) = &mut self.triggers else {
            return SeamReport::default();
        };
        HostedTriggers {
            sweep: &mut *triggers.sweep,
            effects: &*triggers.effects,
        }
        .triggers(input)
    }

    fn warm(&mut self) -> Option<&mut dyn bongos_hosted::warm_pass::WarmSeam> {
        self.warm
            .as_mut()
            .map(|warm| warm as &mut dyn bongos_hosted::warm_pass::WarmSeam)
    }

    fn fix_pass(&mut self) -> bongos_hosted::dispatch::FixPass {
        bongos_hosted::dispatch::FixPass {
            stale_changed: self
                .stale_changed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            waits: self
                .fix_waits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }
}

/// The health step's report `given` with the dead-hold step's, which runs after the give-backs
/// over `store`; with no dead-hold step (the pools crate not installed or off), or with the job
/// budget (`budget`, `github_lanes.job_budget`) off, `given` alone: the step reads and writes
/// nothing then.
pub(crate) fn health_step(
    mut given: SeamReport,
    holds: Option<&mut (dyn PassHolds + 'static)>,
    budget: bool,
    store: &dyn PassStore,
    input: &SeamInput,
) -> SeamReport {
    if let Some(holds) = holds.filter(|_| budget) {
        let released = holds.release(store, input);
        given.holds_released.extend(released.holds_released);
        given.notes.extend(released.notes);
    }
    given
}

/// The watchers step of a pass: the stall and overrun watchers over the hosted lanes' progress
/// ([`bongos_hosted::watch::watch`]); with no rules (supervision not installed or off) nothing.
pub(crate) fn watchers_step(watch: Option<&mut HostWatch>, input: &SeamInput) -> SeamReport {
    match watch {
        Some(watch) => bongos_hosted::watch::watch(watch, input),
        None => SeamReport::default(),
    }
}

/// The token of the dispatcher's provider calls: the actions token the workflow passes, else the
/// job's own token; with neither, `gh`'s own sign-in.
pub fn actions_call() -> CallOptions {
    [ACTIONS_API_ENV, GITHUB_TOKEN_ENV]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .map(|token| CallOptions::with_token(bongos_forge::Token::new(token)))
        .unwrap_or_default()
}

/// The repository the workflows run in: the provider's own variable in a workflow run, else the
/// declared workflow host, else the project's `origin`.
pub fn workflow_repository(loaded: &Loaded) -> Option<RepoRef> {
    if let Some(slug) = std::env::var("GITHUB_REPOSITORY")
        .ok()
        .and_then(|slug| RepoRef::parse(&slug))
    {
        return Some(slug);
    }
    if let Some(host) = &loaded.hosted.workflow_host {
        let url = loaded
            .plan
            .repositories
            .iter()
            .find(|repository| &repository.name == host)
            .map(|repository| repository.url.clone());
        return url.as_deref().and_then(repo_ref_of_url);
    }
    loaded.options.project_repository.clone()
}

/// The task graph of `tree` with the pull request `verdicts` laid on: `None` when they change no
/// result (the graph loaded from the tree is the one to pick over).
pub(crate) fn graph_with_verdicts(
    tree: &bongos_work_model::store::WorkTree,
    verdicts: &[pr_watch::Verdict],
) -> Option<bongos_lanes_model::PickGraph> {
    if verdicts.is_empty() {
        return None;
    }
    let mut tree = tree.clone();
    if pr_watch::with_verdicts(&mut tree, verdicts) == 0 {
        return None;
    }
    let slug = tree.projects.first()?.slug.clone();
    let live = crate::host::live_facts_on_disk(&tree);
    bongos_lanes_model::from_work_tree(&tree, &slug, &live)
}

/// Lays `results` (the results the tasks' remote records carry, by task id) over `tree`, each
/// replacing the result the tree holds, and loads `lanes`' graph again when any changed. Returns
/// how many changed.
pub(crate) fn with_record_results(
    lanes: &mut crate::read_modes::Loaded,
    tree: &mut bongos_work_model::store::WorkTree,
    results: &BTreeMap<String, bongos_work_model::TaskResult>,
) -> usize {
    let mut changed = 0;
    let mut visit = |task: &mut bongos_work_model::store::Task| {
        let Some(file) = task.file.as_mut() else {
            return;
        };
        let Some(result) = results.get(&file.id) else {
            return;
        };
        if file.result.as_ref() != Some(result) {
            file.result = Some(result.clone());
            changed += 1;
        }
    };
    for project in &mut tree.projects {
        project.task.walk_mut(&mut visit);
    }
    for activity in &mut tree.activities {
        for oneoff in &mut activity.oneoffs {
            oneoff.walk_mut(&mut visit);
        }
    }
    if changed > 0
        && let Some(project) = tree.projects.first()
    {
        let live = crate::host::live_facts_on_disk(tree);
        if let Some(graph) = bongos_lanes_model::from_work_tree(tree, &project.slug, &live) {
            lanes.graph = graph;
        }
    }
    changed
}

/// The queues a hosted pass reads for the links of their fixes, and what its plan last said.
#[derive(Clone, Default)]
pub(crate) struct HostedQueues {
    /// The queue names whose records the pass reads; empty while `queues.links` is off.
    pub(crate) names: Vec<String>,
    /// The queues of `names` each hosted kind's `pulls` names, by kind.
    pub(crate) pulls: BTreeMap<String, BTreeSet<String>>,
    /// The fix lines of the last plan, for the pass's report.
    pub(crate) lines: Arc<std::sync::Mutex<Vec<String>>>,
    /// What each waiting fix of the last plan waits on, for the pass record.
    pub(crate) waits: Arc<std::sync::Mutex<Vec<String>>>,
    /// The changed-file records the last plan found stale (task, record version), for the
    /// pass to delete after its report-only return.
    pub(crate) stale_changed: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// Whether `queues.fix_scope` is on: a free fix then says whether it is placed, and the
    /// changed-file records are read.
    pub(crate) fix_scope: bool,
}

impl HostedQueues {
    /// The queues of `names` that each of `kinds` pulls, as `table` declares its `pulls`.
    pub(crate) fn new(
        names: Vec<String>,
        table: &bongos_lanes_model::LaneTable,
        kinds: &[String],
    ) -> Self {
        let pulls = kinds
            .iter()
            .map(|kind| {
                let pulled: BTreeSet<String> = table
                    .kinds
                    .iter()
                    .filter(|declared| &declared.name == kind)
                    .filter_map(|declared| declared.raw.get("pulls"))
                    .flat_map(|pulls| bongos_pools_model::parse_pulls(&pulls.value, pulls.line))
                    .filter_map(|entry| entry.ok().map(|entry| entry.queue))
                    .filter(|queue| names.contains(queue))
                    .collect();
                (kind.clone(), pulled)
            })
            .collect();
        Self {
            names,
            pulls,
            lines: Arc::default(),
            waits: Arc::default(),
            stale_changed: Arc::default(),
            fix_scope: false,
        }
    }
}

/// A queue's record as the pass reads it: its items, each with the engine that took it.
#[derive(serde::Deserialize)]
struct QueueView {
    #[serde(default)]
    items: Vec<QueueViewItem>,
}

#[derive(serde::Deserialize)]
struct QueueViewItem {
    #[serde(default)]
    holder: Option<String>,
    item: bongos_pools_model::Item,
}

/// A fix item that is free for a kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FreeFix {
    /// The item id.
    pub(crate) id: String,
    /// When it was pushed, in unix seconds; `None` when its stamp is not a date.
    pub(crate) pushed_at: Option<u64>,
    /// Whether the item names an area or a path (see `bongos_pools_model::scope::placed`).
    pub(crate) placed: bool,
}

/// What the links of the read queues say for one plan.
#[derive(Default)]
pub(crate) struct QueueFixes {
    /// The wait reason of each task a live fix holds.
    pub(crate) holds: BTreeMap<bongos_lanes_model::TaskId, bongos_lanes_model::WaitReason>,
    /// The free fixes each hosted kind would take, in the order of the queues read.
    pub(crate) ready: BTreeMap<String, Vec<FreeFix>>,
    /// The report's line for each waiting or free fix and each record that could not be read.
    pub(crate) lines: Vec<String>,
    /// The text of each waiting fix's line ("<fix> waits: ..."), the lines of `lines` that say
    /// what a fix waits on.
    pub(crate) waits: Vec<String>,
    /// The changed-file records of tasks finished or gone from the graph: (task, record
    /// version). Only with `queues.fix_scope` on.
    pub(crate) stale_changed: Vec<(String, String)>,
}

/// What the plan knew of the files groups changed, for the paths note of its lines.
enum PathsCheck<'a> {
    /// `queues.fix_scope` is off: no record is read.
    Off,
    /// The records could not be read: no group's files are known.
    Failed(&'a str),
    /// The records were read; these are the groups in flight.
    Read {
        groups: &'a [bongos_pools_model::links::GroupInFlight],
        facts: &'a crate::fix_facts::GraphFacts<'a>,
    },
}

/// What a hosted line adds for an item with paths: off, that paths were not checked; with the
/// records read, each group that may hold the item and has no record yet.
fn paths_note(item: &bongos_pools_model::Item, check: &PathsCheck) -> String {
    if item.paths.is_empty() {
        return String::new();
    }
    match check {
        PathsCheck::Off => "; paths not checked here".to_string(),
        PathsCheck::Failed(error) => format!("; paths not checked against task groups: {error}"),
        PathsCheck::Read { groups, facts } => {
            bongos_pools_model::links::holding_groups(item, groups, *facts)
                .into_iter()
                .filter(|group| group.changed.is_none())
                .map(|group| {
                    format!(
                        "; paths not checked against task group {}: no changed files recorded yet",
                        group.name
                    )
                })
                .collect()
        }
    }
}

/// The changed-file records of `records`, by task; an error naming the first that cannot be
/// read, and then no record counts.
fn read_changed(
    records: &Records,
) -> Result<BTreeMap<bongos_lanes_model::TaskId, crate::fix_facts::Changed>, String> {
    let mut out = BTreeMap::new();
    let mut found: Vec<(&str, &Stored)> = records
        .iter()
        .filter_map(|(key, stored)| match key {
            RecordKey::Hosted(name) => {
                Some((bongos_hosted_model::changed::changed_task(name)?, stored))
            }
            _ => None,
        })
        .collect();
    found.sort_by_key(|(task, _)| *task);
    for (task, stored) in found {
        let record =
            bongos_hosted_model::changed::ChangedRecord::parse(&stored.body).map_err(|error| {
                format!("the changed-file record of {task} could not be read: {error}")
            })?;
        out.insert(
            bongos_lanes_model::TaskId::new(task),
            crate::fix_facts::Changed {
                files: record.files,
                truncated: record.truncated,
            },
        );
    }
    Ok(out)
}

/// The changed-file records of `records` whose task is finished or gone from `graph`, as
/// (task, record version), by task.
fn stale_changed(
    records: &Records,
    graph: &bongos_lanes_model::PickGraph,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            let task = bongos_hosted_model::changed::changed_task(name)?;
            let live = graph
                .task(&bongos_lanes_model::TaskId::new(task))
                .is_some_and(|found| !found.is_finished());
            (!live).then(|| (task.to_string(), stored.version.clone()))
        })
        .collect();
    out.sort();
    out
}

/// Plans the links of the queue records of `queues` in `records` over `graph`. A record that
/// cannot be parsed is skipped and named; a fix is free when the links let it go, nothing holds
/// it and no `after` item of it is outside what was read (as a remote take judges it). `parked`
/// leaves count as parked and `moving` tasks (claimed by a lane, a hosted job's say) as started,
/// since this engine's graph sees neither.
///
/// With `queues.fix_scope` on, the `hosted/changed-*` records of `records` give each group in
/// flight the files its leaves changed, and those of finished or vanished tasks are named in
/// `stale_changed` for the pass to delete; a record that cannot be read leaves every group's
/// files unknown, and the lines of items with paths say so. Off, none is read.
pub(crate) fn queue_fixes(
    queues: &HostedQueues,
    records: &Records,
    graph: &bongos_lanes_model::PickGraph,
    parked: BTreeSet<bongos_lanes_model::TaskId>,
    moving: BTreeSet<bongos_lanes_model::TaskId>,
) -> QueueFixes {
    use bongos_pools_model::links::item_name;
    use bongos_pools_model::{ItemStanding, LinkKind};
    let mut fixes = QueueFixes::default();
    if queues.fix_scope {
        fixes.stale_changed = stale_changed(records, graph);
    }
    if queues.names.is_empty() {
        return fixes;
    }
    let mut read: Vec<(String, QueueViewItem)> = Vec::new();
    for name in &queues.names {
        let Some(stored) = records.get(&RecordKey::Queue(name.clone())) else {
            continue;
        };
        match toml::from_str::<QueueView>(&stored.body) {
            Ok(view) => read.extend(view.items.into_iter().map(|item| (name.clone(), item))),
            Err(error) => fixes.lines.push(format!(
                "queue {name}: its record could not be read and is skipped: {}",
                error.message()
            )),
        }
    }
    let items: Vec<bongos_pools_model::Item> =
        read.iter().map(|(_, entry)| entry.item.clone()).collect();
    let changed = queues.fix_scope.then(|| read_changed(records));
    let facts = crate::fix_facts::GraphFacts::new(graph)
        .with_parked(parked)
        .with_moving(moving)
        .with_changed(changed.clone().and_then(Result::ok));
    let plan = bongos_pools_model::links::plan(&items, &facts);
    let groups = if changed.as_ref().is_some_and(Result::is_ok)
        && items.iter().any(|item| !item.paths.is_empty())
    {
        bongos_pools_model::links::TaskFacts::groups_in_flight(&facts)
    } else {
        Vec::new()
    };
    let check = match &changed {
        None => PathsCheck::Off,
        Some(Err(error)) => PathsCheck::Failed(error),
        Some(Ok(_)) => PathsCheck::Read {
            groups: &groups,
            facts: &facts,
        },
    };
    fixes.holds = crate::fix_facts::fix_holds(&plan);
    let known: BTreeSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
    for (queue, entry) in &read {
        let item = &entry.item;
        let name = item_name(item);
        match plan.items.get(&item.id) {
            Some(ItemStanding::Waits(waits)) => {
                let reasons: Vec<String> = waits.iter().map(ToString::to_string).collect();
                let line = format!(
                    "{name} waits: {}{}",
                    reasons.join(", "),
                    paths_note(item, &check)
                );
                fixes.waits.push(line.clone());
                fixes.lines.push(line);
            }
            Some(ItemStanding::Pickable) if entry.holder.is_none() && item.is_takeable() => {
                if item
                    .after
                    .iter()
                    .any(|link| link.kind == LinkKind::Item && !known.contains(link.id.as_str()))
                {
                    let line = format!("{name} waits: after an item this pass did not read");
                    fixes.waits.push(line.clone());
                    fixes.lines.push(line);
                    continue;
                }
                let kinds: Vec<&str> = queues
                    .pulls
                    .iter()
                    .filter(|(_, pulled)| pulled.contains(queue))
                    .map(|(kind, _)| kind.as_str())
                    .collect();
                let pushed_at = chrono::DateTime::parse_from_rfc3339(&item.pushed.at)
                    .ok()
                    .and_then(|at| u64::try_from(at.timestamp()).ok());
                for kind in &kinds {
                    fixes
                        .ready
                        .entry(kind.to_string())
                        .or_default()
                        .push(FreeFix {
                            id: item.id.clone(),
                            pushed_at,
                            placed: bongos_pools_model::scope::placed(item),
                        });
                }
                if !kinds.is_empty() {
                    fixes.lines.push(format!(
                        "{name} is free for {}{}",
                        kinds.join(", "),
                        paths_note(item, &check)
                    ));
                }
            }
            _ => {}
        }
    }
    fixes
}

/// The work item of a free fix: a `Fix`, aged from when it was pushed. With `fix_scope` on it
/// is `unplaced` when the item names no area and no path.
pub(crate) fn free_fix_item(fix: &FreeFix, fix_scope: bool) -> WorkItem {
    WorkItem {
        id: fix.id.clone(),
        class: WorkClass::Fix,
        since: fix.pushed_at,
        unplaced: fix_scope && !fix.placed,
        ..WorkItem::default()
    }
}

/// The work item of an assignment: a `Finish` when every leaf under its task (the owner it
/// changes, else the assigned task) is finished, otherwise a `Step`. Its `since` is left to the
/// pass, which fills it from the first sighting of the id.
pub(crate) fn assignment_item(
    graph: &bongos_lanes_model::PickGraph,
    assignment: &bongos_lanes_model::Assignment,
) -> WorkItem {
    use bongos_lanes_model::AssignedWork;
    let task = match &assignment.work {
        AssignedWork::Leaf { task, .. } => Some(task),
        AssignedWork::Extension { task, .. } => task.as_ref(),
    };
    let owner = assignment
        .owner_change
        .first()
        .map(|change| &change.task)
        .or(task);
    let finished = owner.is_some_and(|owner| {
        let leaves = graph.leaves_under(owner);
        !leaves.is_empty() && leaves.iter().all(|leaf| leaf.is_finished())
    });
    WorkItem {
        id: task.map_or_else(|| assignment.workflow.clone(), |task| task.0.clone()),
        class: if finished {
            WorkClass::Finish
        } else {
            WorkClass::Step
        },
        ..WorkItem::default()
    }
}

/// What `explain` assigns to each hosted kind over the records of one pass: every remote claim
/// and every released record kept halted or done is claimed elsewhere, and the pick prefers as
/// a job of the kind would.
///
/// The graph is the one of `tree` (the work tree at the commit the pass reads); the pull requests
/// the pass's merged step found merged or closed (`merged`, filled before the plan asks) are laid
/// on it, so a task that waits for a merge is picked in the pass that sees the merge, before the
/// result is written.
///
/// With `queues` naming queues (`queues.links` on), the links of their fixes hold tasks as the
/// picker's holds, and each free fix of a queue a kind pulls is one more work item of that kind,
/// so a lane is started for it; the lane job's own take decides which engine gets it. The fix
/// lines of each plan are kept in `queues.lines`.
pub(crate) fn hosted_explain(
    lanes: crate::read_modes::Loaded,
    tree: bongos_work_model::store::WorkTree,
    merged: Arc<std::sync::Mutex<Vec<pr_watch::Verdict>>>,
    state: bongos_lanes_model::LanesState,
    kinds: Vec<String>,
    switches: bongos_hosted_model::Switches,
    queues: HostedQueues,
    pipelining: bool,
) -> impl Fn(&Records) -> BTreeMap<String, Vec<WorkItem>> + Send + 'static {
    use bongos_lanes_model::{HostedPick, OwnerState, PickOutcome, TaskId, WaitReason, explain};
    move |records| {
        let verdicts = merged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let rebuilt = graph_with_verdicts(&tree, &verdicts);
        let graph = rebuilt.as_ref().unwrap_or(&lanes.graph);
        let mut claimed = BTreeMap::new();
        let mut holders = BTreeMap::new();
        let mut parked = BTreeSet::new();
        // The leaves a lane of some engine works ahead of their parent, by their records.
        let mut ahead_held = BTreeMap::new();
        for (key, stored) in records {
            if let RecordKey::WorkAhead(child) = key
                && let Ok(ahead) =
                    toml::from_str::<crate::remote_claims::WorkAheadClaim>(&stored.body)
                && ahead.lane.is_some()
                && let Some(engine) = ahead.engine.clone()
            {
                let child = TaskId::new(child.clone());
                ahead_held.insert(child.clone(), ahead.held_elsewhere(&child, &engine));
                continue;
            }
            let RecordKey::Task(id) = key else {
                continue;
            };
            let Ok(claim) = toml::from_str::<crate::remote_claims::TaskClaim>(&stored.body) else {
                continue;
            };
            let task = TaskId::new(id.clone());
            if let Some(lane) = &claim.lane {
                let engine = claim
                    .engine
                    .as_ref()
                    .map_or("an engine", |engine| engine.as_str())
                    .to_string();
                holders.insert(task.clone(), engine.clone());
                claimed.insert(
                    task,
                    WaitReason::Held {
                        reason: format!("{id} is claimed by {lane} on {engine}"),
                    },
                );
            } else if claim.state == Some(OwnerState::Halted) {
                parked.extend(
                    graph
                        .leaves_under(&task)
                        .into_iter()
                        .map(|leaf| leaf.id.clone()),
                );
                claimed.insert(task, WaitReason::Other(format!("{id} is halted")));
            } else if claim.released_done(crate::remote_claims::leaves_now(graph, &task).as_ref()) {
                claimed.insert(
                    task,
                    WaitReason::Other(format!("{id} is {}", crate::remote_claims::DONE_TEXT)),
                );
            }
        }
        let moving: BTreeSet<TaskId> = holders.keys().cloned().collect();
        let fixes = queue_fixes(&queues, records, graph, parked, moving);
        *queues
            .lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fixes.lines.clone();
        *queues
            .waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fixes.waits.clone();
        *queues
            .stale_changed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fixes.stale_changed.clone();
        // Enough lanes of the kind that every task it would take is counted.
        let lanes_of_kind = u32::try_from(graph.walk().count())
            .unwrap_or(u32::MAX)
            .max(1);
        kinds
            .iter()
            .map(|kind| {
                let counts = lanes
                    .table
                    .kinds
                    .iter()
                    .map(|declared| {
                        let count = if &declared.name == kind {
                            lanes_of_kind
                        } else {
                            0
                        };
                        (declared.name.clone(), count)
                    })
                    .collect();
                let mut options = crate::dispatcher::pick_options_with(
                    None,
                    &state,
                    graph,
                    &lanes.table,
                    counts,
                    None,
                    lanes.options.stamp.clone(),
                );
                options.claimed_elsewhere = claimed.clone();
                options.holds.extend(fixes.holds.clone());
                options.pipelining = pipelining;
                options.work_ahead_held = ahead_held.clone();
                options.hosted = Some(HostedPick {
                    two_lanes: switches.two_lanes,
                    stacking: switches.stacking,
                    holders: holders.clone(),
                });
                let dry = explain(graph, &state, &lanes.table, &options);
                let mut items: Vec<WorkItem> = dry
                    .per_lane
                    .iter()
                    .filter(|(lane, _)| &lane.kind == kind)
                    .filter_map(|(_, outcome)| match outcome {
                        PickOutcome::Assign(assignment) => Some(assignment),
                        _ => None,
                    })
                    .map(|assignment| assignment_item(graph, assignment))
                    .collect();
                items.extend(
                    fixes
                        .ready
                        .get(kind)
                        .into_iter()
                        .flatten()
                        .map(|fix| free_fix_item(fix, queues.fix_scope)),
                );
                (kind.clone(), items)
            })
            .collect()
    }
}

/// `github dispatch [--report]`: one dispatcher pass. It sets the engine-only secrets from the
/// hosted settings first (as `github prepare` does), since a dispatcher runs no prepare.
fn dispatch(repo: ProjectRepo, report_only: bool, cx: &mut App) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    let read = repo
        .state()
        .ok_or_else(|| anyhow!("the project's state is not open"))
        .and_then(|state| state.read(crate::read_modes::read_pick_state));
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            bail!(AUTHORITY_REFUSAL);
        };
        // A host that just started writes nothing until its first refresh reached the remote and
        // the adoption of the remote main that refresh started decided, so both are waited for.
        if let Some(system) = repo.opened_authority() {
            system
                .refresh()
                .await
                .context("refreshing the project's shared state")?;
            system.settled().await;
        }
        let project = repo.location().id.clone();
        let settings = hosted_settings_shown(&repo, hosted_read_async(&cx)).await;
        cx.update(|cx| {
            hosted_settings_read(&project, settings, cx);
            watch_hosted_settings(&repo, cx);
        });
        let loaded = load(&repo, true, plan_settings_async(&cx)).await?;
        let stale_workflows = loaded.budget.stale_workflows.clone();
        let (mut lanes, mut tree) =
            crate::read_modes::load_with_tree(repo.location(), usize::MAX).await?;
        // The results live in the engines' work stores, not in the definitions: the tasks' remote
        // records carry them to this pass.
        let task_keys: Vec<RecordKey> = lanes
            .graph
            .walk()
            .filter_map(|task| crate::remote_claims::task_key(&task.id).ok())
            .collect();
        match remote.state.read_fresh(&task_keys).await {
            Ok(fresh) => {
                let results = crate::remote_claims::record_results(
                    task_keys
                        .iter()
                        .filter_map(|key| Some((key, fresh.get(key)?.body.as_str()))),
                );
                with_record_results(&mut lanes, &mut tree, &results);
            }
            Err(error) => log::warn!("github dispatch: reading the tasks' results: {error:#}"),
        }
        let read = read?;
        let forge = GhForge::new();
        let call = actions_call();
        let slug = workflow_repository(&loaded)
            .context("the repository the workflows run in is not known (GITHUB_REPOSITORY)")?;
        let kinds: Vec<String> = loaded
            .plan
            .kinds
            .iter()
            .map(|kind| kind.name.clone())
            .collect();
        let task_ids: Vec<String> = lanes.graph.walk().map(|task| task.id.0.clone()).collect();
        // Where each task's branch syncs, for the tree of the work a dead job pushed.
        let targets = cx.update(|cx| {
            task_ids
                .iter()
                .filter_map(|task| {
                    let target = bongos_work_engine::branch_sync::task_target(task, true, cx)?;
                    Some((task.clone(), target))
                })
                .collect::<BTreeMap<_, _>>()
        });
        // The pull requests of the tasks' results, as the work tree at the commit the pass reads
        // shows them: a dispatcher on a fresh runner has no work store of its own to ask.
        let merged_enabled = cx.update(|cx| {
            pr_watch::PollSettings::current(cx).is_some_and(|settings| settings.enabled)
        });
        let watched = if merged_enabled {
            pr_watch::watched(&tree)
        } else {
            Vec::new()
        };
        let merged_found = Arc::new(std::sync::Mutex::new(Vec::new()));
        // Only the dispatcher pass sweeps the triggers of a hosted project.
        let shown = repo.shown_commit().await.map(|shown| shown.0);
        let (triggers_text, queues_text, pools_text) = match &shown {
            Ok(commit) => (
                triggers_text_at(&repo, commit).await,
                definitions_text_at(&repo, commit, QUEUES_DEFINITIONS_FILE).await,
                definitions_text_at(&repo, commit, POOLS_DEFINITIONS_FILE).await,
            ),
            Err(_) => (String::new(), String::new(), String::new()),
        };
        let definitions = match &shown {
            Ok(commit) => crate::accept_graph::definitions_at(&repo, commit).await,
            Err(_) => None,
        };
        // The watcher declarations in force at that commit.
        let watcher_files = match &shown {
            Ok(commit) => watcher_files_at(&repo, commit).await,
            Err(error) => Err(format!("{error:#}")),
        };
        // The project's halt and alert triggers, one for each step that fires them, made before
        // the pass's thread starts (they fire nothing when none are set).
        let (watch_triggers, health_triggers) =
            cx.update(|cx| (stop_triggers(&project, cx), stop_triggers(&project, cx)));
        let watch = cx
            .update(|cx| {
                let factory = cx.try_global::<HostedHooks>()?.pass_watch.clone()?;
                factory(watcher_files, cx)
            })
            .map(|rules| HostWatch {
                state: remote.state.clone(),
                project: project.clone(),
                rules,
                triggers: watch_triggers,
            });
        let request = PassTriggersRequest {
            project: project.clone(),
            engine: remote.engine.clone(),
            state: remote.state.clone(),
            retry: remote.retry,
            triggers_text,
            queues_text,
            tasks: task_facts(&lanes.graph),
            repositories: loaded
                .plan
                .repositories
                .iter()
                .map(|repository| Repository {
                    name: repository.name.clone(),
                    url: repository.url.clone(),
                    token_variable: repository.token.clone(),
                    keep: Vec::new(),
                })
                .collect(),
            self_healing: loaded.hosted.self_healing.clone(),
            unattended_approvals: loaded.hosted.approvals.unattended,
        };
        let code = CodeRefs {
            repositories: request.repositories.clone(),
            state_dir: paths::state_dir().clone(),
            headless: std::env::current_exe().context("finding this executable")?,
        };
        let warm = HostWarm::of(&loaded.plan, code.clone(), Arc::new(GhForge::new()));
        let warm_on = warm.is_some();
        // The health step gives back the queue items of hosted jobs that died.
        let item_give_back = cx.update(|cx| {
            let factory = cx.try_global::<HostedHooks>()?.item_give_back.clone()?;
            factory(
                ItemGiveBackRequest {
                    project: project.clone(),
                    engine: request.engine.clone(),
                    state: request.state.clone(),
                    retry: request.retry,
                    self_healing: request.self_healing.clone(),
                    queues_text: request.queues_text.clone(),
                    definitions: definitions.clone(),
                },
                cx,
            )
        });
        let triggers = cx.update(|cx| {
            let factory = cx.try_global::<HostedHooks>()?.pass_triggers.clone()?;
            factory(request, cx)
        });
        // The health step also releases the pool holds of hosted jobs that died, only with the job
        // budget on.
        let budget = job_budget_async(&cx);
        let holds = cx.update(|cx| {
            if !budget {
                return None;
            }
            let factory = cx.try_global::<HostedHooks>()?.pass_holds.clone()?;
            factory(
                PassHoldsRequest {
                    project: project.clone(),
                    pools_text,
                },
                cx,
            )
        });
        // The health step files its stops only with self-healing on; off, no sink is even asked
        // for.
        let health_sink = if loaded.hosted.self_healing.enabled {
            cx.update(|cx| {
                stop_sink(
                    &project,
                    &loaded.hosted.self_healing,
                    loaded.hosted.approvals.unattended,
                    cx,
                )
            })
        } else {
            None
        };
        let mut seams = HostSeams {
            fans: PassState {
                state: remote.state.clone(),
                code: Some(code),
            },
            triggers,
            holds,
            budget,
            watch,
            warm,
            stale_changed: Arc::default(),
            fix_waits: Arc::default(),
            health: HostHealth {
                state: remote.state.clone(),
                locks: repo.opened_authority().and_then(|system| system.locks()),
                targets,
                project: project.clone(),
                unattended_approvals: loaded.hosted.approvals.unattended,
                run_reporting: cx.update(|cx| {
                    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.run_reporting)
                }),
                sink: health_sink,
                retry: remote.retry,
                executor: cx.background_executor().clone(),
                triggers: health_triggers,
                item_give_back,
            },
            merged: HostMerged {
                enabled: merged_enabled,
                watched,
                found: merged_found.clone(),
            },
        };
        let pipelining = cx.update(|cx| crate::dispatcher::pipelining_setting(cx));
        let view_settings = loaded.hosted.clone();
        let view_kinds = kinds.clone();
        // The queues whose fixes' links the plan follows: none while `queues.links` is off.
        // The fix queue is read too while self-healing is on, for the health step's releases; the
        // plan follows the links of the link queues alone.
        let queue_names = cx
            .update(|cx| {
                let factory = cx.try_global::<HostedHooks>()?.pass_queues.clone()?;
                Some(factory(
                    &lanes.table,
                    &kinds,
                    &loaded.hosted.self_healing,
                    cx,
                ))
            })
            .unwrap_or_default();
        let read_queues = queue_names.read();
        let mut queues = HostedQueues::new(queue_names.links, &lanes.table, &kinds);
        queues.fix_scope = queue_names.fix_scope;
        seams.stale_changed = queues.stale_changed.clone();
        seams.fix_waits = queues.waits.clone();
        let fix_lines = queues.lines.clone();
        // Where each merge found lands, read from the tree before the plan takes it.
        let landing_tree = merged_enabled.then(|| tree.clone());
        let explain = hosted_explain(
            lanes,
            tree,
            merged_found.clone(),
            read.state,
            kinds.clone(),
            loaded.hosted.switches,
            queues.clone(),
            pipelining,
        );
        let options = PassOptions {
            engine: remote.engine.as_str().to_string(),
            report_only,
            now: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
            settings: loaded.hosted.clone(),
            kinds,
            task_ids,
            repo: slug,
            git_ref: String::new(),
            call,
            queues: read_queues,
            budget,
        };
        let state = PassState {
            state: remote.state.clone(),
            code: None,
        };
        // The alert sync after the pass, on the pass's thread: its own call options and time.
        let alert_call = options.call.clone();
        let alert_now = options.now;
        let alert_settings = loaded.hosted.clone();
        let alert_time_limits = seams.health.run_reporting;
        let alert_plan = loaded.plan.clone();
        let alert_origin = loaded.options.project_repository.clone();
        let alert_project = project.clone();
        let publish_project = project.clone();
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let mut options = options;
            let git_ref = match std::env::var(DEFAULT_BRANCH_ENV) {
                Ok(branch) if !branch.is_empty() => Ok(branch),
                _ => forge
                    .repo_view(&options.call, &options.repo)
                    .map(|info| info.default_branch)
                    .map_err(|error| format!("reading {}: {error}", options.repo)),
            };
            let result = git_ref.and_then(|git_ref| {
                options.git_ref = git_ref;
                run_pass(&state, &forge, &mut seams, &explain, &options)
                    .map_err(|error| error.to_string())
            });
            // The live warm runs hold jobs of the total cap: the view counts them as the plan did.
            let warm_runs = match &result {
                Ok(report) if warm_on && report.failure.is_none() => {
                    warm_runs_listed(&forge, &options.call, &options.repo)
                }
                _ => Vec::new(),
            };
            let result = result.map(|report| {
                let alert_sync = if report_only {
                    AlertSync::default()
                } else {
                    let alert_forge = GhForge::new().with_timeout(ALERT_CALL_TIMEOUT);
                    let env = |name: &str| std::env::var(name).ok();
                    let healing = &alert_settings.self_healing;
                    let retry_rounds =
                        (healing.enabled && healing.retries).then_some(healing.retry_rounds);
                    let fix_items_read = move |body: &str| {
                        fix_items_with(body, retry_rounds)
                            .map_err(|error| error.message().to_string())
                    };
                    alerts_after_pass(AfterPass {
                        forge: &alert_forge,
                        pass_call: &alert_call,
                        store: &state,
                        now: alert_now,
                        env: &env,
                        settings: &alert_settings,
                        plan: &alert_plan,
                        project: &alert_project,
                        project_repository: alert_origin.as_ref(),
                        report: &report,
                        read: &fix_items_read,
                        time_limits: alert_time_limits,
                    })
                };
                (report, warm_runs, alert_sync)
            });
            tx.send(result).ok();
        });
        let (report, warm_runs, alert_sync) = rx
            .await
            .map_err(|_| anyhow!("the dispatcher pass ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        let merged = std::mem::take(
            &mut *merged_found
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if !merged.is_empty() {
            // On the tasks' remote records too, which the next pass reads them from.
            let waiter =
                crate::remote_claims::ExecutorWaiter::new(cx.background_executor().clone());
            for verdict in &merged {
                let result = crate::remote_claims::ClaimResult {
                    kind: bongos_work_model::ResultKind::Pr,
                    url: Some(verdict.url.clone()),
                    state: Some(verdict.state),
                    landed: landing_tree.as_ref().and_then(|tree| {
                        pr_watch::landed_of(verdict, tree, bongos_work_model::now())
                    }),
                };
                let task = bongos_lanes_model::TaskId::new(verdict.task.clone());
                if let Err(error) = crate::remote_claims::publish_result(
                    remote.state.as_ref(),
                    &task,
                    Some(&result),
                    remote.retry,
                    &waiter,
                )
                .await
                {
                    log::warn!("github dispatch: publishing the result of {task}: {error}");
                }
            }
            let written = cx.update(|cx| pr_watch::apply(merged, cx)).await;
            log::info!("github dispatch: {written} pull request result(s) written");
        }
        let view = hosted_view(&report, &warm_runs, &view_settings, &view_kinds, budget);
        cx.update(|cx| publish_hosted_view(&publish_project, view, cx));
        let fix_lines = std::mem::take(
            &mut *fix_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let mut text = report.text();
        if let Some(line) = bongos_hosted::github_words::stale_line(&stale_workflows) {
            text.push_str("github dispatch: ");
            text.push_str(&line);
            text.push('\n');
        }
        for line in &alert_sync.lines {
            text.push_str("github dispatch: ");
            text.push_str(line);
            text.push('\n');
        }
        let text = with_fix_lines(text, &fix_lines);
        // A sync that kept failing fails the job, so the failure shows; the pass did its work.
        if let Some(reason) = &alert_sync.failing {
            return Err(anyhow!("{text}github dispatch: alerts: {reason}"));
        }
        Ok(json!({ "message": text }))
    })
}

/// The pass's answer `text` with a `fix` line for each of `lines`.
pub(crate) fn with_fix_lines(mut text: String, lines: &[String]) -> String {
    for line in lines {
        text.push_str("github dispatch: fix ");
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// How long one provider call of the alert sync after a pass may take.
const ALERT_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// What the alert sync after a pass is given.
pub(crate) struct AfterPass<'a> {
    /// The provider, as it is: never a retrying wrapper, which forwards no issue call.
    pub(crate) forge: &'a dyn bongos_forge::Forge,
    /// The pass's own call options: the project repository's visibility is read with them, never
    /// with the alert token, which cannot see a private project repository.
    pub(crate) pass_call: &'a CallOptions,
    pub(crate) store: &'a dyn PassStore,
    /// The pass's time, unix seconds.
    pub(crate) now: u64,
    /// The value of a variable: the alert token and the secrets the scrub hides.
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    pub(crate) settings: &'a HostedSettings,
    pub(crate) plan: &'a HostedPlan,
    /// The project's id, which the issues' markers name.
    pub(crate) project: &'a str,
    /// The project repository (the checkout's `origin`), when known.
    pub(crate) project_repository: Option<&'a RepoRef>,
    pub(crate) report: &'a bongos_hosted::dispatch::PassReport,
    /// Reads the items of the fix queue's record body ([`fix_items_of`]).
    pub(crate) read: &'a dyn Fn(&str) -> Result<Vec<bongos_hosted::alert_needs::FixItem>, String>,
    /// Whether a run at the job time limit is reported (`github_lanes.run_reporting`).
    pub(crate) time_limits: bool,
}

/// The alert sync after a pass: with alerts on, the needs of the pass's read are collected, the
/// alert repository is synced with them through the alert token (read from the environment by
/// the name `[alerts] token` gives), and `hosted/alerts` is swapped at the version the pass read
/// (a lost swap reads it again and syncs once more). Returns the report's `alerts:` lines.
///
/// With alerts off it calls nothing, reads no token and no record, and returns nothing. It
/// changes nothing of the pass record, a start or a claim; it holds no lock. Its `failing` is set
/// when the sync did not go well on several passes in a row, and the dispatcher then fails the
/// job after the pass did its work.
/// A pass that ended early (`failure` set, as a rate limit leaves it) still syncs, but its plan
/// and watchers saw too little to close a held dispatch or a watcher's issue.
pub(crate) fn alerts_after_pass(after: AfterPass<'_>) -> AlertSync {
    if !after.settings.alerts.is_on() {
        return AlertSync::default();
    }
    let collected = bongos_hosted::alert_needs::collect(&need_inputs(&after).inputs());
    let key = RecordKey::Hosted(bongos_hosted_model::alerts::ALERTS_RECORD.to_string());
    let stored = after.report.records.get(&key).cloned();
    sync_alert_record(
        &AlertSyncCx {
            forge: after.forge,
            pass_call: after.pass_call,
            store: after.store,
            now: after.now,
            env: after.env,
            settings: after.settings,
            plan: after.plan,
            project: after.project,
            project_repository: after.project_repository,
        },
        &collected,
        stored,
    )
}

/// What [`sync_alert_record`] needs besides the needs and the stored alert record.
pub(crate) struct AlertSyncCx<'a> {
    pub(crate) forge: &'a dyn bongos_forge::Forge,
    pub(crate) pass_call: &'a CallOptions,
    pub(crate) store: &'a dyn PassStore,
    pub(crate) now: u64,
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    pub(crate) settings: &'a HostedSettings,
    pub(crate) plan: &'a HostedPlan,
    pub(crate) project: &'a str,
    pub(crate) project_repository: Option<&'a RepoRef>,
}

/// What the alert sync of a pass came to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct AlertSync {
    /// The report's `alerts:` lines.
    pub(crate) lines: Vec<String>,
    /// Why the pass fails for its alert sync: the sync did not go well on
    /// [`bongos_hosted_model::alerts::ALERT_FAIL_AFTER`] passes in a row
    /// ([`bongos_hosted_model::alerts::failing_reason`]).
    pub(crate) failing: Option<String>,
}

/// Syncs the alert repository with `collected` and swaps `hosted/alerts` at the version of
/// `stored` (a lost swap reads it again and syncs once more). An alert configuration that cannot
/// sync (no usable alert repository or token) writes only a refused sync to the record, so it
/// counts as a failed pass too. Returns the `alerts:` lines and whether the pass fails for them.
pub(crate) fn sync_alert_record(
    after: &AlertSyncCx<'_>,
    collected: &bongos_hosted::alert_needs::Collected,
    stored: Option<bongos_hosted::dispatch::Stored>,
) -> AlertSync {
    use bongos_hosted::alert_sync::{ALERT_CHECK_EVERY, SyncInput, sync};
    use bongos_hosted_model::alerts::{
        ALERTS_RECORD, AlertsRecord, SyncOutcome as Outcome, failing_reason,
    };

    let alerts = &after.settings.alerts;
    if !alerts.is_on() {
        return AlertSync::default();
    }
    let Some(alert_repo) = alerts.issue_repository.as_deref().and_then(RepoRef::parse) else {
        return unusable_alert_config(
            after.store,
            stored,
            after.now,
            "the alert repository is not owner/name",
            "alerts: the alert repository is not owner/name; nothing is written".into(),
        );
    };
    let Some(token_name) = alerts.token.as_deref() else {
        return unusable_alert_config(
            after.store,
            stored,
            after.now,
            "no alert token is named ([alerts] token)",
            "alerts: no alert token is named ([alerts] token); nothing is written".into(),
        );
    };
    let Some(token) = (after.env)(token_name).filter(|value| !value.is_empty()) else {
        return unusable_alert_config(
            after.store,
            stored,
            after.now,
            "the alert token is not set",
            format!(
                "alerts: the alert token {token_name} is not set; nothing is written (it must be a \
                 fine-grained token that can only manage the issues of the alert repository)"
            ),
        );
    };
    let alert_call = CallOptions::with_token(bongos_forge::Token::new(token));

    let scrub = bongos_hosted::scrub::for_alerts(
        after.plan,
        after.project_repository,
        alert_repo.as_str(),
        Some(token_name),
        after.env,
    );
    let scrub_text = |text: &str| scrub.text(text);
    let mut probe_repos: Vec<RepoRef> = after.project_repository.into_iter().cloned().collect();
    probe_repos.extend(
        after
            .plan
            .repositories
            .iter()
            .filter_map(|repository| repo_ref_of_url(&repository.url)),
    );

    let key = RecordKey::Hosted(ALERTS_RECORD.to_string());
    let mut stored = stored;
    let mut lines = Vec::new();
    for attempt in 0..2 {
        let record = match stored
            .as_ref()
            .map(|stored| AlertsRecord::parse(&stored.body))
        {
            Some(Ok(record)) => Some(record),
            Some(Err(error)) => {
                lines.push(format!("alerts: {error}; it is written anew"));
                None
            }
            None => None,
        };
        // The visibility the sync records is refreshed daily; within the day the record's holds.
        let known = record.as_ref().filter(|record| {
            let checked = record.visibility.checked_at;
            record.repository == alert_repo.as_str()
                && checked != 0
                && checked <= after.now
                && after.now - checked < ALERT_CHECK_EVERY
        });
        let project_private = match known {
            Some(record) => Some(record.visibility.project_private),
            None => after.project_repository.and_then(|repo| {
                after
                    .forge
                    .repo_view(after.pass_call, repo)
                    .ok()
                    .map(|info| info.private && info.visibility != "public")
            }),
        };
        let outcome = sync(&SyncInput {
            forge: after.forge,
            call: &alert_call,
            repo: &alert_repo,
            probe_repos: probe_repos.clone(),
            project_private,
            project_id: after.project,
            collected: collected,
            record: record.as_ref(),
            settings: alerts,
            scrub: &scrub_text,
            now: after.now,
        });
        let failing = failing_reason(&outcome.record);
        let body = match outcome.record.to_toml() {
            Ok(body) => body,
            Err(error) => {
                lines.extend(outcome.notes);
                lines.push(format!("alerts: {error}; the record is not written"));
                return AlertSync { lines, failing };
            }
        };
        let write = PassWrite {
            key: key.clone(),
            expected: stored.as_ref().map(|stored| stored.version.clone()),
            body,
        };
        let error = match after.store.swap(vec![write]) {
            Ok(()) => {
                lines.extend(outcome.notes);
                if outcome.record.sync.outcome == Outcome::Ok {
                    lines.push(format!(
                        "alerts: {} needs, {} open issues",
                        collected.needs.len(),
                        outcome.record.open.len()
                    ));
                }
                return AlertSync { lines, failing };
            }
            Err(error) => error,
        };
        let reread = if attempt == 0 {
            after.store.read_fresh(std::slice::from_ref(&key))
        } else {
            Err(error)
        };
        match reread {
            Ok(records) => stored = records.get(&key).cloned(),
            Err(error) => {
                lines.extend(outcome.notes);
                lines.push(format!(
                    "alerts: the alert record was not written: {}",
                    scrub.text(&error)
                ));
                return AlertSync { lines, failing };
            }
        }
    }
    AlertSync {
        lines,
        failing: None,
    }
}

/// [`sync_alert_record`] for an alert configuration that cannot sync: no sync runs and nothing
/// is written to the alert repository, but `hosted/alerts` is swapped at the version of `stored`
/// with a refused sync of `reason` (a lost swap reads it again once), so the pass counts as
/// failed. `line` tells why in the report.
fn unusable_alert_config(
    store: &dyn PassStore,
    stored: Option<bongos_hosted::dispatch::Stored>,
    now: u64,
    reason: &str,
    line: String,
) -> AlertSync {
    use bongos_hosted_model::alerts::{ALERTS_RECORD, AlertsRecord, failing_reason};

    let key = RecordKey::Hosted(ALERTS_RECORD.to_string());
    let mut stored = stored;
    let mut lines = vec![line];
    let mut failing = None;
    for attempt in 0..2 {
        // A record that does not parse is written anew, as the sync does.
        let prev = stored
            .as_ref()
            .and_then(|stored| AlertsRecord::parse(&stored.body).ok());
        let record = bongos_hosted::alert_sync::unusable_record(prev.as_ref(), reason, now);
        failing = failing_reason(&record);
        let body = match record.to_toml() {
            Ok(body) => body,
            Err(error) => {
                lines.push(format!("alerts: {error}; the record is not written"));
                break;
            }
        };
        let write = PassWrite {
            key: key.clone(),
            expected: stored.as_ref().map(|stored| stored.version.clone()),
            body,
        };
        let error = match store.swap(vec![write]) {
            Ok(()) => break,
            Err(error) => error,
        };
        let reread = if attempt == 0 {
            store.read_fresh(std::slice::from_ref(&key))
        } else {
            Err(error)
        };
        match reread {
            Ok(records) => stored = records.get(&key).cloned(),
            Err(error) => {
                lines.push(format!("alerts: the alert record was not written: {error}"));
                break;
            }
        }
    }
    AlertSync { lines, failing }
}

/// What the needs of the alert sync read from one pass (see [`alerts_after_pass`]).
fn need_inputs<'a>(after: &'a AfterPass<'_>) -> NeedInputsOwned<'a> {
    let report = after.report;
    let verify_failed = report
        .records
        .get(&RecordKey::Hosted(
            bongos_hosted::dispatch::VERIFY_RECORD.to_string(),
        ))
        .and_then(|stored| {
            toml::from_str::<bongos_hosted::dispatch::VerifyRecord>(&stored.body).ok()
        })
        .filter(|record| !record.passed);
    let watch = report
        .seams
        .watch_alerts
        .iter()
        .map(|alert| bongos_hosted::alert_needs::WatcherLine {
            watcher: alert.watcher.clone(),
            run: alert.run.clone(),
            task: alert.task.clone(),
            key: alert.key.clone(),
            text: alert.text.clone(),
            hard: alert.hard,
        })
        .collect();
    let healing = &after.settings.self_healing;
    let fix_items = healing
        .enabled
        .then_some(healing.queue.as_deref())
        .flatten()
        .and_then(|queue| report.records.get(&RecordKey::Queue(queue.to_string())))
        .map(|stored| (after.read)(&stored.body));
    let pause_seen = bongos_hosted::dispatch::pause_input(
        &report.records,
        report
            .record
            .as_ref()
            .and_then(|record| record.pause_seen.as_ref()),
        after.now,
    );
    NeedInputsOwned {
        after,
        verify_failed,
        watch,
        fix_items,
        pause_seen,
    }
}

/// The owned parts of the needs' inputs, lent to [`bongos_hosted::alert_needs::NeedInputs`].
struct NeedInputsOwned<'a> {
    after: &'a AfterPass<'a>,
    verify_failed: Option<bongos_hosted::dispatch::VerifyRecord>,
    watch: Vec<bongos_hosted::alert_needs::WatcherLine>,
    fix_items: Option<Result<Vec<bongos_hosted::alert_needs::FixItem>, String>>,
    pause_seen: Option<bongos_hosted_model::dispatch::PauseInput>,
}

impl NeedInputsOwned<'_> {
    fn inputs(&self) -> bongos_hosted::alert_needs::NeedInputs<'_> {
        let report = self.after.report;
        bongos_hosted::alert_needs::NeedInputs {
            records: &report.records,
            settings: self.after.settings,
            hold: report.plan.held,
            verify_failed: self.verify_failed.as_ref(),
            pause_seen: self.pause_seen,
            now: self.after.now,
            watch: &self.watch,
            fix_items: self.fix_items.clone(),
            // A pass cut short (a rate limit) planned with a default plan over a partial listing.
            runs_complete: report.failure.is_none(),
            watch_complete: report.seams.watch_complete(),
            time_limits: self.after.time_limits,
            kind_holds: report.kind_holds(),
        }
    }
}

/// What the views of the hosted lanes read after a pass or a desktop read: live jobs per cap, why
/// hosted lanes take nothing, the held tasks, the hosted runs, and where it was read.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct HostedView {
    pub(crate) caps: Vec<crate::lanes_rows::CapUsage>,
    /// The halted tasks holding no lane, from the records the view already read.
    pub(crate) halted: bongos_hosted::alert_needs::HeldRead,
    pub(crate) waits: Vec<crate::dry_run::HostedWait>,
    pub(crate) held: Vec<(String, crate::remote_claims::TaskClaim)>,
    pub(crate) runs: BTreeMap<String, (String, Option<String>)>,
    /// The progress the lane refs among the records carry, by lane.
    pub(crate) progress: Vec<(bongos_lanes_model::LaneId, Progress)>,
    /// Where the records were read; `None` for a pass, which reads them live.
    pub(crate) provenance: Option<Provenance>,
}

/// The view of one pass, from what the pass saw: its records and the lane runs it listed, with
/// the warm runs `warm_runs` (empty for a plan with no warm profile).
///
/// Under the job budget (`budget`) the cap waits are the plan's own ([`plan_waits`]).
pub(crate) fn hosted_view(
    report: &bongos_hosted::dispatch::PassReport,
    warm_runs: &[bongos_forge::RunInfo],
    settings: &HostedSettings,
    kinds: &[String],
    budget: bool,
) -> HostedView {
    let runs: Vec<bongos_forge::RunInfo> =
        report.lane_runs.iter().chain(warm_runs).cloned().collect();
    hosted_view_with(
        report
            .records
            .iter()
            .map(|(key, stored)| (key, stored.body.as_str())),
        &runs,
        settings,
        kinds,
        budget.then_some(report.plan.waits.as_slice()),
    )
}

/// The cap waits a fair plan's `waits` stand for: a full kind or the lanes' room reads as a full
/// cap, a full fan-out as the fan cap, once each, in the plan's order.
pub(crate) fn plan_waits(
    waits: &[bongos_hosted_model::dispatch::Wait],
) -> Vec<crate::dry_run::HostedWait> {
    use crate::dry_run::HostedWait;
    use bongos_hosted_model::dispatch::WaitReason;
    let mut out: Vec<HostedWait> = Vec::new();
    for wait in waits {
        let shown = match (wait.reason, &wait.kind) {
            (WaitReason::KindCapFull, Some(kind)) => HostedWait::CapFull { name: kind.clone() },
            (WaitReason::FanOutFull, _) => HostedWait::FanCapFull {
                name: "fan-out".into(),
            },
            _ => HostedWait::CapFull {
                name: "total".into(),
            },
        };
        if !out.contains(&shown) {
            out.push(shown);
        }
    }
    out
}

/// How many runs of one lane workflow a desktop read lists.
const DESKTOP_RUNS_LIMIT: u32 = 50;

/// The runs of the warm workflow on `slug`, each with its `workflow` set to
/// [`bongos_hosted::warm_pass::WARM_WORKFLOW`] so the view tells them from the lane runs; a
/// failed listing is logged and counts none.
fn warm_runs_listed(
    forge: &dyn bongos_forge::Forge,
    call: &CallOptions,
    slug: &RepoRef,
) -> Vec<bongos_forge::RunInfo> {
    let workflow = bongos_hosted::warm_pass::WARM_WORKFLOW;
    let mut runs = forge
        .runs_list(call, slug, workflow, DESKTOP_RUNS_LIMIT)
        .unwrap_or_else(|error| {
            log::warn!("github: listing the runs of {workflow}: {error}");
            Vec::new()
        });
    for run in &mut runs {
        run.workflow = workflow.to_string();
    }
    runs
}

/// The runs of every hosted kind's lane workflow on `slug`, and of the warm workflow when `warm`
/// (the plan has a warm profile), or the first lane listing's error.
pub(crate) fn lane_runs_listed(
    forge: &dyn bongos_forge::Forge,
    call: &CallOptions,
    slug: &RepoRef,
    kinds: &[String],
    warm: bool,
) -> Result<Vec<bongos_forge::RunInfo>, String> {
    let mut runs = Vec::new();
    for kind in kinds {
        let workflow = bongos_hosted_model::dispatch::workflow_file(kind);
        let listed = forge
            .runs_list(call, slug, &workflow, DESKTOP_RUNS_LIMIT)
            .map_err(|error| format!("listing the runs of {workflow}: {error}"))?;
        runs.extend(listed);
    }
    if warm {
        runs.extend(warm_runs_listed(forge, call, slug));
    }
    Ok(runs)
}

/// The view a desktop shows from a fresh remote read: the tasks' records, the lane workflows'
/// runs (or why they could not be listed, which leaves the caps unknown and names no full cap),
/// and where the records were read.
pub(crate) fn desktop_hosted_view<'a>(
    records: impl IntoIterator<Item = (&'a RecordKey, &'a str)>,
    runs: Result<Vec<bongos_forge::RunInfo>, String>,
    settings: &HostedSettings,
    kinds: &[String],
    provenance: Provenance,
) -> HostedView {
    let listed = runs.as_ref().ok().cloned().unwrap_or_default();
    let mut view = hosted_view_of(records, &listed, settings, kinds);
    if let Err(error) = runs {
        log::warn!("github: {error}; the caps line is left out");
        view.caps.clear();
        view.waits.retain(|wait| {
            !matches!(
                wait,
                crate::dry_run::HostedWait::CapFull { .. }
                    | crate::dry_run::HostedWait::FanCapFull { .. }
            )
        });
    }
    view.provenance = Some(provenance);
    view
}

/// Reads what the hosted views show from the remote, for the desktop's `github: status` and
/// `github: sync` (on a runner only the dispatcher pass fills them): the remote records of the
/// project's tasks, of every planned lane slot (whose progress carries the fan branches the Lanes
/// view and the Runs panel show) and of the fans, and the runs of the lane workflows. Its forge
/// calls block, so it runs on a background thread.
pub async fn read_hosted_view(repo: &ProjectRepo, settings: PlanSettings) -> Result<HostedView> {
    let loaded = load(repo, true, settings).await?;
    let (lanes, _tree) = crate::read_modes::load_with_tree(repo.location(), usize::MAX).await?;
    let keys: Vec<RecordKey> = lanes
        .graph
        .walk()
        .filter_map(|task| crate::remote_claims::task_key(&task.id).ok())
        .collect();
    let records =
        read_records_with_status(repo, keys, &planned_kinds(&loaded), fan_cap(&loaded), false)
            .await
            .context("reading the tasks' shared state")?;
    let kinds: Vec<String> = loaded
        .plan
        .kinds
        .iter()
        .map(|kind| kind.name.clone())
        .collect();
    let runs = match workflow_repository(&loaded) {
        Some(slug) => lane_runs_listed(
            &GhForge::new(),
            &actions_call(),
            &slug,
            &kinds,
            !loaded.plan.warm.is_empty(),
        ),
        None => Err("the repository the workflows run in is not known".to_string()),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let provenance = bongos_project_repo::fresh_read_provenance(
        repo.opened_authority().as_deref(),
        "hosted",
        now,
    );
    Ok(desktop_hosted_view(
        records
            .iter()
            .map(|(key, stored)| (key, stored.body.as_str())),
        runs,
        &loaded.hosted,
        &kinds,
        provenance,
    ))
}

/// The view of `records` (each key with its body) and the runs `runs`: the lane runs, and the
/// warm runs as [`warm_runs_listed`] gives them (their `workflow` the warm workflow's file).
pub(crate) fn hosted_view_of<'a>(
    records: impl IntoIterator<Item = (&'a RecordKey, &'a str)>,
    runs: &[bongos_forge::RunInfo],
    settings: &HostedSettings,
    kinds: &[String],
) -> HostedView {
    hosted_view_with(records, runs, settings, kinds, None)
}

/// [`hosted_view_of`], with the plan's waits (`plan`) taking the place of the cap waits it works
/// out itself.
pub(crate) fn hosted_view_with<'a>(
    records: impl IntoIterator<Item = (&'a RecordKey, &'a str)>,
    runs: &[bongos_forge::RunInfo],
    settings: &HostedSettings,
    kinds: &[String],
    plan: Option<&[bongos_hosted_model::dispatch::Wait]>,
) -> HostedView {
    use crate::dry_run::HostedWait;
    use crate::lanes_rows::{CapUsage, HOSTED_PLACE};

    let (warm_runs, lane_runs): (Vec<bongos_forge::RunInfo>, Vec<bongos_forge::RunInfo>) = runs
        .iter()
        .cloned()
        .partition(|run| run.workflow == bongos_hosted::warm_pass::WARM_WORKFLOW);
    let live: Vec<&bongos_forge::RunInfo> = lane_runs
        .iter()
        .filter(|run| run.status != "completed")
        .collect();
    let live_of = |kind: &str| {
        let prefix = format!("bongos {kind}-");
        live.iter()
            .filter(|run| {
                run.name
                    .strip_prefix(&prefix)
                    .is_some_and(|slot| slot.parse::<u32>().is_ok())
            })
            .count() as u32
    };
    let records: Vec<(&RecordKey, &str)> = records.into_iter().collect();
    let stored: bongos_hosted::dispatch::Records = records
        .iter()
        .map(|(key, body)| {
            (
                (*key).clone(),
                bongos_hosted::dispatch::Stored {
                    version: String::new(),
                    body: (*body).to_string(),
                },
            )
        })
        .collect();
    let fans = bongos_hosted::fan_pass::listed_fans(&stored).0;
    let fan_jobs = bongos_hosted::fan_pass::live(&fans);
    // Every live warm run, named yet or not, holds a job of the total cap, as the plan counts it.
    let warm_jobs = bongos_hosted::warm_pass::live_runs(&warm_runs);
    let mut caps = Vec::new();
    let mut waits = Vec::new();
    let total = CapUsage {
        name: "total".into(),
        live: kinds.iter().map(|kind| live_of(kind)).sum::<u32>() + fan_jobs + warm_jobs,
        cap: settings.caps.total,
    };
    if total.live >= total.cap {
        waits.push(HostedWait::CapFull {
            name: total.name.clone(),
        });
    }
    let total_live = total.live;
    caps.push(total);
    if !fans.is_empty() {
        let usage = CapUsage {
            name: "fan-out".into(),
            live: fan_jobs,
            cap: settings.caps.fan_out,
        };
        // The plan's all-or-nothing rule: a demand waits when the live jobs and its own
        // size together pass the cap, and one that starts counts for the demands after it.
        let mut simulated = fan_jobs;
        let mut total_used = total_live;
        let mut over_cap = false;
        for demand in bongos_hosted::fan_pass::demands(&fans) {
            if simulated + demand.wanted > usage.cap {
                over_cap = true;
            } else if total_used + demand.wanted <= settings.caps.total {
                simulated += demand.wanted;
                total_used += demand.wanted;
            }
        }
        if over_cap {
            waits.push(HostedWait::FanCapFull {
                name: usage.name.clone(),
            });
        }
        caps.push(usage);
    }
    for kind in kinds {
        let usage = CapUsage {
            name: kind.clone(),
            live: live_of(kind),
            cap: settings.caps.kind_cap(kind),
        };
        if usage.live >= usage.cap {
            waits.push(HostedWait::CapFull {
                name: usage.name.clone(),
            });
        }
        caps.push(usage);
    }
    if !settings.switches.dispatch {
        waits.push(HostedWait::SwitchOff {
            name: "dispatch".into(),
        });
    }
    if !settings.switches.health_actions {
        waits.push(HostedWait::SwitchOff {
            name: "health_actions".into(),
        });
    }

    if let Some(plan) = plan {
        waits.retain(|wait| {
            !matches!(
                wait,
                HostedWait::CapFull { .. } | HostedWait::FanCapFull { .. }
            )
        });
        waits.extend(plan_waits(plan));
    }
    let mut held = Vec::new();
    let mut progress = Vec::new();
    for (key, body) in records {
        if let RecordKey::Lane { lane, .. } = key {
            if let (Some(lane), Ok(claim)) = (
                bongos_lanes_model::LaneId::parse(lane),
                toml::from_str::<crate::remote_claims::LaneClaim>(body),
            ) && let Some(lane_progress) = claim.progress
            {
                progress.push((lane, lane_progress));
            }
            continue;
        }
        let RecordKey::Task(task) = key else {
            continue;
        };
        let Ok(claim) = toml::from_str::<crate::remote_claims::TaskClaim>(body) else {
            continue;
        };
        // The ending the note names (a held task reads as its fix queued); only while
        // self-healing is on, so with it off every wait reads as it always did.
        let ending = settings
            .self_healing
            .enabled
            .then(|| {
                claim
                    .note
                    .as_ref()
                    .and_then(bongos_hosted::github_words::note_ending)
            })
            .flatten();
        if claim.lane.is_some() {
            let engine = claim.engine.as_ref().map_or("an engine", |e| e.as_str());
            waits.push(HostedWait::RemoteClaim {
                engine: engine.to_string(),
            });
            if let Some(ending) = ending {
                waits.push(HostedWait::Ended(ending));
            }
            held.push((task.clone(), claim));
        } else if claim.state == Some(bongos_lanes_model::OwnerState::Halted) {
            waits.push(match ending {
                Some(ending) => HostedWait::Ended(ending),
                None => HostedWait::Halted,
            });
        } else if claim.released_done(None) {
            waits.push(HostedWait::FinishedWaitingToMerge);
        } else if let Some(ending) = ending {
            waits.push(HostedWait::Ended(ending));
        }
    }
    held.sort_by(|a, b| a.0.cmp(&b.0));

    let runs = live
        .iter()
        .map(|run| {
            (
                run.id.to_string(),
                (HOSTED_PLACE.to_string(), Some(run.url.clone())),
            )
        })
        .collect();
    let halted = bongos_hosted::alert_needs::held_tasks(
        &stored,
        fix_items_in(
            &stored,
            settings.self_healing.queue.as_deref(),
            retry_rounds_of(&settings.self_healing),
        )
        .as_deref(),
    );
    HostedView {
        caps,
        halted,
        waits,
        held,
        runs,
        progress,
        provenance: None,
    }
}

/// The link of every listed branch, by its placement request and index: its job's log link, or its
/// round's run link until the job is listed.
pub(crate) fn branch_links(
    progress: &[(bongos_lanes_model::LaneId, Progress)],
) -> BTreeMap<(String, u32), String> {
    progress
        .iter()
        .flat_map(|(_, progress)| &progress.fans)
        .flat_map(|fan| {
            fan.indexes.iter().filter_map(|index| {
                let link = index
                    .job_url
                    .clone()
                    .or_else(|| index.run_url.clone())
                    .filter(|url| !url.is_empty())?;
                Some(((fan.request.clone(), index.index), link))
            })
        })
        .collect()
}

/// The branches whose hosted job was lost and given another round, by request and index: the
/// round they run in again, `None` while they wait for it.
pub(crate) fn branch_retries(
    progress: &[(bongos_lanes_model::LaneId, Progress)],
) -> BTreeMap<(String, u32), Option<u32>> {
    use bongos_lanes_model::BranchState;
    progress
        .iter()
        .flat_map(|(_, progress)| &progress.fans)
        .flat_map(|fan| {
            fan.indexes.iter().filter_map(|index| {
                let round = match index.state {
                    BranchState::Retry => None,
                    BranchState::Dispatched | BranchState::Running if index.round > Some(1) => {
                        index.round
                    }
                    _ => return None,
                };
                Some(((fan.request.clone(), index.index), round))
            })
        })
        .collect()
}

/// The hosted view of each project, by project id: what the Lanes view, the dry run and the
/// worked-on section read for a project. Set by [`publish_hosted_view`].
#[derive(Default, Clone)]
pub struct HostedViews(pub BTreeMap<String, HostedView>);

impl gpui::Global for HostedViews {}

impl HostedViews {
    /// The view last published for `project`; `None` when it never was.
    pub fn of<'a>(project: &str, cx: &'a App) -> Option<&'a HostedView> {
        cx.try_global::<Self>()?.0.get(project)
    }
}

impl HostedView {
    /// The live jobs per cap.
    pub fn caps(&self) -> &[crate::lanes_rows::CapUsage] {
        &self.caps
    }

    /// Where the records were read; live when the view does not say.
    pub fn read_provenance(&self) -> Provenance {
        self.provenance.unwrap_or(Provenance::Live)
    }

    /// The held tasks, each with the claim on its ref.
    pub fn held(&self) -> &[(String, crate::remote_claims::TaskClaim)] {
        &self.held
    }

    /// The progress of the lanes, by lane.
    pub fn progress(&self) -> &[(bongos_lanes_model::LaneId, Progress)] {
        &self.progress
    }
}

/// Replaces `project`'s hosted view in one update. The Runs panel's globals hold the union over
/// every project's view.
pub fn publish_hosted_view(project: &str, view: HostedView, cx: &mut App) {
    crate::lanes_rows::HostedHalted::set(view.halted.clone(), cx);
    let mut views = cx.try_global::<HostedViews>().cloned().unwrap_or_default();
    views.0.insert(project.to_string(), view);
    let mut infos = BTreeMap::new();
    let mut links = BTreeMap::new();
    let mut retries = BTreeMap::new();
    for view in views.0.values() {
        infos.extend(view.runs.clone());
        links.extend(branch_links(&view.progress));
        retries.extend(branch_retries(&view.progress));
    }
    bongos_workflow::runs_panel::HostedBranchLinks::set(links, cx);
    bongos_workflow::runs_panel::HostedBranchRetries::set(retries, cx);
    bongos_workflow::runs_panel::HostedRunInfos::set(infos, cx);
    cx.set_global(views);
}

/// The limit of each probe of the agent CLI in the verify job's tries: a first start right after
/// the install can be slow, so each try waits longer than the one before.
const AGENT_PROBE_TRIES: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(10),
    std::time::Duration::from_secs(20),
    std::time::Duration::from_secs(40),
];

/// Reads the agent's health for the verify job: probes, and when the CLI did not answer
/// `--version`, probes again with the next (longer) limit of `tries`.
pub(crate) async fn agent_check(
    tries: &[std::time::Duration],
    cx: &mut gpui::AsyncApp,
) -> Result<String, String> {
    for timeout in tries {
        cx.update(|cx| bongos_workflow::engine::refresh_claude_check_with_timeout(*timeout, cx))
            .await;
        if let Some(found) = cx.update(|cx| bongos_workflow::engine::claude_check_now(cx)) {
            return found;
        }
    }
    let last = tries.last().copied().unwrap_or_default();
    Err(format!(
        "the agent's `--version` probe did not answer within {} s after {} tries, so the check could not run",
        last.as_secs_f64(),
        tries.len()
    ))
}

/// The runner checks of a verify job, each run before the job's checks are read.
pub(crate) struct RanChecks {
    sandbox: Result<String, String>,
    agent: Result<String, String>,
    clones: BTreeMap<String, Result<String, FailureReason>>,
    pushes: BTreeMap<String, Result<String, String>>,
    profile: Result<String, String>,
    /// The alert token check, probed by [`bongos_hosted::verify_job::probe_alert_token`]; `None`
    /// with alerts off.
    alert_token: Option<bongos_hosted::dispatch::VerifyCheck>,
}

impl RunnerChecks for RanChecks {
    fn sandbox(&mut self) -> Result<String, String> {
        self.sandbox.clone()
    }

    fn agent(&mut self) -> Result<String, String> {
        self.agent.clone()
    }

    fn clone_repository(&mut self, repository: &Repository) -> Result<String, FailureReason> {
        self.clones
            .get(&repository.name)
            .cloned()
            .unwrap_or(Err(FailureReason::RepositoryUnavailable))
    }

    fn push_repository(&mut self, repository: &Repository) -> Result<String, String> {
        self.pushes
            .get(&repository.name)
            .cloned()
            .unwrap_or_else(|| Ok("the write access was not probed".into()))
    }

    fn profile(&mut self) -> Result<String, String> {
        self.profile.clone()
    }

    fn alert_token(&mut self) -> Option<bongos_hosted::dispatch::VerifyCheck> {
        self.alert_token.clone()
    }
}

/// The sandbox probe the verify job runs: a fresh one, as the profile's install steps may have
/// installed the sandbox since this process first asked.
pub(crate) const VERIFY_SANDBOX_PROBE: fn() -> Option<String> =
    bongos_confine::sandbox_unavailable_reason_now;

/// The runner checks of the verify job on this runner, for `project`. The profile check runs
/// first, as its install steps may install what the others look for; then the node sandbox (by
/// `sandbox_probe`), the agent CLI (its health read again) and a clone of each of `repositories`.
pub(crate) async fn runner_checks(
    project: &str,
    repositories: Vec<Repository>,
    sandbox_probe: impl FnOnce() -> Option<String> + Send + 'static,
    cx: &mut gpui::AsyncApp,
) -> Result<RanChecks> {
    let profile = match cx.update(|cx| {
        let hook = cx.try_global::<HostedHooks>()?.verify.clone()?;
        Some(hook(project, cx))
    }) {
        Some(check) => check.await,
        None => Err("no profile check is set in this process, so it could not run".into()),
    };

    let sandbox = cx
        .background_spawn(async move {
            match sandbox_probe() {
                None => Ok("a node sandbox starts on this runner".to_string()),
                Some(why) => Err(format!(
                    "the node sandbox does not start on this runner: {why}"
                )),
            }
        })
        .await;

    let agent = agent_check(&AGENT_PROBE_TRIES, cx).await;

    let headless = std::env::current_exe().context("finding this executable")?;
    let mut clones = BTreeMap::new();
    let mut pushes = BTreeMap::new();
    for repository in repositories {
        let outcome = checkouts::prepare(
            paths::state_dir(),
            &headless,
            std::slice::from_ref(&repository),
        )
        .await
        .map(|_| format!("cloned {}", repository.name))
        .map_err(|error| error.failure_reason());
        if outcome.is_ok() {
            let probed = repository.clone();
            let push = cx
                .background_spawn(async move {
                    bongos_hosted::verify_job::probe_push(&GhForge::new(), &probed, &|name| {
                        std::env::var(name).ok()
                    })
                })
                .await;
            pushes.insert(repository.name.clone(), push);
        }
        clones.insert(repository.name.clone(), outcome);
    }

    Ok(RanChecks {
        sandbox,
        agent,
        clones,
        pushes,
        profile,
        alert_token: None,
    })
}

/// The verify job's alert hook: with alerts on and the alert token set, syncs the failed-verify
/// need of `record` (a pass closes it). Does nothing otherwise: no forge call, no record read.
pub(crate) fn verify_alerts(
    forge: &dyn bongos_forge::Forge,
    store: &dyn PassStore,
    settings: &HostedSettings,
    plan: &HostedPlan,
    project_repository: Option<&RepoRef>,
    project: &str,
    record: &bongos_hosted::dispatch::VerifyRecord,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    if !settings.alerts.is_on() {
        return Vec::new();
    }
    let token_set = settings
        .alerts
        .token
        .as_deref()
        .and_then(env)
        .is_some_and(|value| !value.is_empty());
    if !token_set {
        return Vec::new();
    }
    let key = RecordKey::Hosted(bongos_hosted_model::alerts::ALERTS_RECORD.to_string());
    let stored = match store.read_fresh(std::slice::from_ref(&key)) {
        Ok(mut records) => records.remove(&key),
        Err(error) => return vec![format!("alerts: the alert record was not read: {error}")],
    };
    let now = unix_now();
    sync_alert_record(
        &AlertSyncCx {
            forge,
            pass_call: &actions_call(),
            store,
            now,
            env,
            settings,
            plan,
            project,
            project_repository,
        },
        &bongos_hosted::alert_needs::verify_collected(record),
        stored,
    )
    .lines
}

/// `github verify-job`: the verify job on this runner. Every check runs, then the record
/// is written by one swap ([`bongos_hosted::verify_job`]). A record that says failed is an error
/// with the job's lines, so the workflow step fails.
fn verify_job(repo: ProjectRepo, nonce: String, cx: &mut App) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            bail!(AUTHORITY_REFUSAL);
        };
        // The job's first write waits for the first refresh and the adoption it started.
        if let Some(system) = repo.opened_authority() {
            system
                .refresh()
                .await
                .context("refreshing the project's shared state")?;
            system.settled().await;
        }
        let project = repo.location().id.clone();
        let loaded = load(&repo, true, plan_settings_async(&cx)).await?;

        // The alert hook reads the alert token in this process; no project script of the profile
        // check may inherit it.
        if loaded.hosted.alerts.is_on() {
            bongos_workflow::builtin_run::withhold_from_checks(loaded.hosted.alerts.token.clone());
        }
        let repositories = bongos_hosted::verify_job::repositories(&loaded.plan);
        let checks = runner_checks(&project, repositories, VERIFY_SANDBOX_PROBE, cx).await?;
        let project_url = loaded
            .plan
            .tokens
            .project_repository
            .as_deref()
            .and_then(|name| std::env::var(name).ok())
            .filter(|url| !url.trim().is_empty());
        let slug = workflow_repository(&loaded)
            .context("the repository the workflows run in is not known (GITHUB_REPOSITORY)")?;
        let input = VerifyInput {
            nonce,
            plan: loaded.plan.clone(),
            project_url,
        };
        let state = PassState {
            state: remote.state.clone(),
            code: None,
        };
        let alert_settings = loaded.hosted.clone();
        let alert_plan = loaded.plan.clone();
        let alert_origin = loaded.options.project_repository.clone();
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let forge = GhForge::new();
            let call = actions_call();
            let git_ref = match std::env::var(DEFAULT_BRANCH_ENV) {
                Ok(branch) if !branch.is_empty() => Ok(branch),
                _ => forge
                    .repo_view(&call, &slug)
                    .map(|info| info.default_branch)
                    .map_err(|error| error.to_string()),
            };
            let read_file = |path: &str| match &git_ref {
                Ok(git_ref) => forge
                    .file_view(&call, &slug, path, git_ref)
                    .map(|file| file.text)
                    .map_err(|error| error.to_string()),
                Err(error) => Err(format!("the default branch of {slug}: {error}")),
            };
            let mut checks = checks;
            let mut lines = Vec::new();
            let alert_forge = GhForge::new();
            let env = |name: &str| std::env::var(name).ok();
            checks.alert_token = bongos_hosted::verify_job::probe_alert_token(
                &alert_forge,
                &alert_settings.alerts,
                &env,
            );
            let mut alerts = |record: &bongos_hosted::dispatch::VerifyRecord| {
                verify_alerts(
                    &alert_forge,
                    &state,
                    &alert_settings,
                    &alert_plan,
                    alert_origin.as_ref(),
                    &project,
                    record,
                    &env,
                )
            };
            let code = bongos_hosted::verify_job::run_verify_job_with(
                &input,
                &mut checks,
                &read_file,
                &state,
                &mut alerts,
                &mut |line| lines.push(line.to_string()),
            );
            tx.send((code, lines)).ok();
        });
        let (code, lines) = rx
            .await
            .map_err(|_| anyhow!("the verify job ended without an answer"))?;
        let text = lines.join("\n");
        if code == bongos_hosted::verify_job::EXIT_PASSED {
            Ok(json!({ "message": text }))
        } else {
            Err(anyhow!(text))
        }
    })
}

/// `github cache-key`, `cache-budget`, `cache-prune`, `cache-place` and `cache-fit`: what the keys of a profile's keyed caches are read from
/// ([`bongos_hosted::cache_words::KeyRequest`]), taken from the plan. The calling process reads
/// the tree with the warm repository's token and writes the step's output file from its own
/// environment: this host may serve several steps and holds neither. A plan that does not load
/// is an answer too ([`bongos_hosted::cache_words::answer_of`]), so the step goes on without the
/// cache; only a project repository in a transaction is refused.
fn cache_key(repo: ProjectRepo, profile: String, cx: &mut App) -> Task<Result<Value>> {
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let plan = load(&repo, true, plan_settings_async(&cx))
            .await
            .map(|loaded| (loaded.plan, loaded.hosted.cache.quota_gb))
            .map_err(|error| format!("{error:#}"));
        let quota_gb = plan.as_ref().map_or(0, |(_, quota_gb)| *quota_gb);
        let answer = bongos_hosted::cache_words::answer_of(
            plan.as_ref().map(|(plan, _)| plan),
            &profile,
            quota_gb,
        );
        Ok(json!({ "message": answer.to_string() }))
    })
}

/// `github warm`: what the warm job of a profile works from
/// ([`bongos_hosted::warm_job::WarmRequest`]), taken from the plan. The calling process clones the
/// warm repository with its token, writes the step's output file and runs the `[warm]` command
/// from its own environment: this host may serve several steps and holds neither. A plan that
/// does not load is an answer too ([`bongos_hosted::warm_job::answer_of`]), which fails the job;
/// only a project repository in a transaction is refused.
fn warm(repo: ProjectRepo, profile: String, cx: &mut App) -> Task<Result<Value>> {
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let plan = load(&repo, true, plan_settings_async(&cx))
            .await
            .map(|loaded| loaded.plan)
            .map_err(|error| format!("{error:#}"));
        let answer = bongos_hosted::warm_job::answer_of(plan.as_ref(), &profile);
        Ok(json!({ "message": answer.to_string() }))
    })
}

fn handle(payload: Value, _peer: &PeerIdentity, cx: &mut App) -> Task<Result<Value>> {
    let started = (|| {
        if !is_enabled(cx) {
            bail!(GITHUB_OFF);
        }
        let verb = payload["verb"]
            .as_str()
            .context("the github command names no verb")?
            .to_string();
        let mut args = Vec::new();
        if payload["json"].as_bool().unwrap_or(false) {
            args.push("--json".to_string());
        }
        let project = HostCommands::dispatching_project(cx)
            .context("open exactly one project repository to serve this command")?;
        let repo = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
            .ok_or_else(|| anyhow!("project {project} is not open here"))?;
        Ok((verb, args, repo))
    })();
    let (verb, args, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    match verb.as_str() {
        "prepare" => return prepare(repo, cx),
        "preflight" => return preflight(repo, cx),
        "dispatch" => {
            let report_only = payload["report"].as_bool().unwrap_or(false);
            return dispatch(repo, report_only, cx);
        }
        "verify-job" => {
            let Some(nonce) = payload["nonce"].as_str().map(str::to_string) else {
                return Task::ready(Err(anyhow!("github verify-job names no nonce")));
            };
            return verify_job(repo, nonce, cx);
        }
        "cache-key" | "cache-budget" | "cache-prune" | "cache-place" | "cache-fit" => {
            let Some(profile) = payload["profile"].as_str().map(str::to_string) else {
                return Task::ready(Err(anyhow!("github {verb} names no profile")));
            };
            return cache_key(repo, profile, cx);
        }
        "warm" => {
            let Some(profile) = payload["profile"].as_str().map(str::to_string) else {
                return Task::ready(Err(anyhow!("github warm names no profile")));
            };
            return warm(repo, profile, cx);
        }
        "give-back" => return give_back(repo, payload, cx),
        "progress" => return progress(repo, payload, cx),
        "evidence-write" => return evidence_write(repo, payload, cx),
        "evidence" => return evidence_read(repo, payload, cx),
        "healing" => return healing(repo, payload, cx),
        "cancel-check" => return cancel_check(repo, cx),
        "run-live" => {
            let Some(run) = payload["run"].as_str() else {
                return Task::ready(Err(anyhow!("github run-live names no run")));
            };
            return Task::ready(Ok(run_live_answer(run, cx)));
        }
        "release" => return release_task(repo, payload, cx),
        "clear-pause" => return clear_pause(repo, payload, cx),
        "firing" => return claim_firing_verb(repo, payload, cx),
        "planned-pick" => return planned_pick(repo, cx),
        "branch" => return crate::github_branch::branch(repo, payload, cx),
        _ => {}
    }
    let limits = api_limits(cx);
    let reporting = run_reporting(cx);
    let settings = plan_settings(cx);
    cx.background_spawn(async move {
        let message = match run(
            &repo,
            &verb,
            &args,
            true,
            reporting,
            limits,
            settings,
            unix_now(),
        )
        .await
        {
            Ok(message) => message,
            // A report that found something failing: the text is the answer, the code its exit.
            Err(refusal) if refusal.report => {
                return Ok(json!({ "message": refusal.message, "exit": refusal.code }));
            }
            Err(refusal) => return Err(anyhow!(refusal.message)),
        };
        Ok(json!({ "message": message }))
    })
}

fn github_mode(args: &[String], _reader: &StateReader, cx: &mut App) -> Task<Result<String>> {
    let started = (|| {
        if !is_enabled(cx) {
            return Err(anyhow::Error::new(ReadExit::message(1, GITHUB_OFF)));
        }
        let Some((verb, rest)) = args.split_first() else {
            return Err(anyhow::Error::new(ReadExit::message(
                2,
                "github needs a verb: requirements, status, dispatch, job, finish, prepare, verify-job, branch, cache-key, warm, cache-budget, cache-prune, cache-place, cache-fit, release or clear-pause",
            )));
        };
        let repo = read_only_repo(&location(cx)?)?;
        Ok((verb.clone(), rest.to_vec(), repo))
    })();
    let (verb, rest, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    let limits = api_limits(cx);
    let reporting = run_reporting(cx);
    let settings = plan_settings(cx);
    cx.background_spawn(async move {
        run(
            &repo,
            &verb,
            &rest,
            true,
            reporting,
            limits,
            settings,
            unix_now(),
        )
        .await
        .map_err(|refusal| {
            anyhow::Error::new(if refusal.report {
                ReadExit {
                    code: refusal.code,
                    stdout: refusal.message,
                    stderr: String::new(),
                }
            } else {
                ReadExit::message(refusal.code, refusal.message)
            })
        })
    })
}

/// Answers `verb` for `repo`: the authority first, then what the verb reads.
#[allow(clippy::too_many_arguments)]
async fn run(
    repo: &ProjectRepo,
    verb: &str,
    args: &[String],
    enabled: bool,
    run_reporting: bool,
    limits: bongos_hosted::requirements_api::ApiLimits,
    settings: PlanSettings,
    now: u64,
) -> Result<String, Refusal> {
    let budget = settings.budget;
    let local = in_transaction(repo).await;
    let mut loaded = if !local && matches!(verb, "requirements" | "status") {
        let mut loaded = load(repo, enabled, settings)
            .await
            .map_err(|error| Refusal {
                code: 1,
                message: format!("{error:#}"),
                report: false,
            })?;
        loaded.limits = limits;
        loaded.run_reporting = run_reporting;
        Some(loaded)
    } else {
        None
    };
    if verb == "status"
        && let Some(loaded) = loaded.as_mut()
    {
        // Blocking, so `loaded` is not held across an await.
        let fix_queue = loaded.hosted.self_healing.queue.clone();
        let records = smol::block_on(read_status_records(
            repo,
            &planned_kinds(loaded),
            fan_cap(loaded),
            budget,
            fix_queue.as_deref(),
        ))
        .map_err(|error| Refusal {
            code: 1,
            message: format!("{error:#}"),
            report: false,
        })?;
        loaded.live = Some(live_counts(loaded, &records));
        loaded.held = Some(held_view_of(
            &records,
            fix_queue.as_deref(),
            retry_rounds_of(&loaded.hosted.self_healing),
        ));
        loaded.budget = bongos_hosted::github_words::BudgetStatus::read(
            budget,
            now,
            &records,
            loaded.budget.fan_file_pending,
            std::mem::take(&mut loaded.budget.stale_workflows),
        );
        let record = records
            .get(&RecordKey::Hosted(
                bongos_hosted_model::alerts::ALERTS_RECORD.to_string(),
            ))
            .and_then(|stored| bongos_hosted_model::alerts::AlertsRecord::parse(&stored.body).ok());
        loaded.alerts =
            bongos_hosted::github_words::AlertsView::build(&loaded.hosted.alerts, record.as_ref());
    }
    answer(
        verb,
        args,
        local,
        || loaded.ok_or_else(|| "nothing was loaded".to_string()),
        &GhForge::new(),
    )
}

/// The hosted settings' `timing.push_interval_minutes` of `repo` at `commit`; the default when
/// there is no hosted settings file or it cannot be read.
pub(crate) async fn push_interval_minutes(repo: &ProjectRepo, commit: &str) -> u32 {
    let hosted_path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let read = match file_at(repo, commit, &hosted_path).await {
        Ok(Some(text)) => HostedSettings::parse(&text).ok(),
        Ok(None) => None,
        Err(error) => {
            log::warn!("lanes: reading {hosted_path}: {error:#}");
            None
        }
    };
    read.unwrap_or_default().timing.push_interval_minutes
}

/// The profiles of `repo` at `commit` (`definitions/profiles/<slug>/profile.toml`); one that does
/// not parse is left out, as the profile crate leaves it out ([`load_at`] reads the same files
/// and parses them in [`plan_from_files`]).
#[cfg(test)]
pub(crate) async fn profiles_at(repo: &ProjectRepo, commit: &str) -> Result<Vec<Profile>> {
    Ok(profile_texts_at(repo, commit)
        .await?
        .iter()
        .filter_map(|(path, text)| parsed_profile(path, text))
        .collect())
}

/// The text of each `definitions/profiles/<slug>/profile.toml` of `repo` at `commit`, by path.
async fn profile_texts_at(repo: &ProjectRepo, commit: &str) -> Result<Vec<(String, String)>> {
    let folder = format!("{DEFINITIONS_DIR}/profiles/");
    let listed = repo
        .git()
        .run(
            &repo.location().repository,
            &["ls-tree", "--name-only", commit, "--", &folder],
        )
        .await?;
    let mut texts = Vec::new();
    for entry in listed.lines().filter(|line| !line.trim().is_empty()) {
        let path = format!("{entry}/profile.toml");
        if let Some(text) = file_at(repo, commit, &path).await? {
            texts.push((path, text));
        }
    }
    Ok(texts)
}

/// The profile of `text`; one that does not parse is left out, as the profile crate leaves it out.
fn parsed_profile(path: &str, text: &str) -> Option<Profile> {
    match parse_profile(path, text) {
        Ok(profile) => Some(profile),
        Err(problem) => {
            log::warn!("github: {problem}; the profile is left out");
            None
        }
    }
}

/// The definition hash of each workflow of the project layer of `repo` at `commit`, by its name:
/// the hash a run of it records, over the files of its folder. A folder whose `workflow.toml`
/// names no workflow is left out.
pub(crate) async fn project_workflow_hashes(
    repo: &ProjectRepo,
    commit: &str,
) -> BTreeMap<String, String> {
    let root = format!("{DEFINITIONS_DIR}/workflows/");
    let repository = &repo.location().repository;
    let Ok(listed) = repo
        .git()
        .run_raw(
            repository,
            &["ls-tree", "-r", "-z", "--name-only", commit, "--", &root],
        )
        .await
    else {
        return BTreeMap::new();
    };
    let mut folders: BTreeMap<String, Vec<(std::path::PathBuf, Vec<u8>)>> = BTreeMap::new();
    for path in listed.split(|byte| *byte == 0) {
        let path = String::from_utf8_lossy(path).into_owned();
        let Some((folder, relative)) = path
            .strip_prefix(&root)
            .and_then(|rest| rest.split_once('/'))
        else {
            continue;
        };
        let Ok(bytes) = repo
            .git()
            .run_raw(repository, &["show", &format!("{commit}:{path}")])
            .await
        else {
            continue;
        };
        folders
            .entry(folder.to_string())
            .or_default()
            .push((relative.into(), bytes));
    }
    folders
        .into_values()
        .filter_map(|files| {
            let text = files
                .iter()
                .find(|(relative, _)| relative.as_os_str() == "workflow.toml")
                .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())?;
            let name = text
                .parse::<toml::Table>()
                .ok()?
                .get("name")?
                .as_str()?
                .to_string();
            Some((
                name,
                bongos_workflow::definitions::definition_hash_of_files(files),
            ))
        })
        .collect()
}

/// The reasons the hosted plan cannot be built; [`load`] fails with it, so a caller can take the
/// errors with `downcast_ref`.
#[derive(Debug)]
pub struct PlanBuildError(pub Vec<bongos_hosted_model::plan::PlanError>);

impl std::fmt::Display for PlanBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reasons: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        write!(f, "the hosted plan cannot be built: {}", reasons.join("; "))
    }
}

impl std::error::Error for PlanBuildError {}

/// The lane table read when the project has none.
const NO_LANES: &str = "schema = 1\n";

/// The files [`plan_from_files`] reads, from `repo` at `commit`: the hosted settings, the project
/// file, the lane table, the triggers and every profile, at their checkout-relative paths.
async fn plan_files_at(repo: &ProjectRepo, commit: &str) -> Result<DefinitionFiles> {
    let mut files = DefinitionFiles::new();
    let lanes_path = format!("{DEFINITIONS_DIR}/{LANES_FOLDER}/{LANES_FILE}");
    for path in [
        format!("{DEFINITIONS_DIR}/{HOSTED_FILE}"),
        project_file_path(),
        lanes_path,
    ] {
        if let Some(text) = file_at(repo, commit, &path).await? {
            files.insert(path, text);
        }
    }
    let triggers = triggers_text_at(repo, commit).await;
    if !triggers.is_empty() {
        files.insert(
            format!("{DEFINITIONS_DIR}/{TRIGGERS_DEFINITIONS_FILE}"),
            triggers,
        );
    }
    for (path, text) in profile_texts_at(repo, commit).await? {
        files.insert(path, text);
    }
    Ok(files)
}

/// The hosted plan of `files` (checkout-relative paths, as [`DefinitionFiles`] holds them), under
/// the job budget, warm setup and cache limits of `settings`. Pure: no Git, forge or clock. Fails as
/// [`load`] fails, with [`PlanBuildError`] when the plan cannot be built.
pub fn plan_from_files(files: &DefinitionFiles, settings: PlanSettings) -> Result<HostedPlan> {
    hosted_and_plan_from_files(files, settings).map(|(_, plan, _, _)| plan)
}

/// [`plan_from_files`] with the hosted settings it read.
fn hosted_and_plan_from_files(
    files: &DefinitionFiles,
    settings: PlanSettings,
) -> Result<(HostedSettings, HostedPlan, ProjectFile, Vec<Profile>)> {
    let PlanSettings {
        budget,
        warm_setup,
        cache_limits,
        scoped_tokens: _,
    } = settings;
    let text = |path: &str| {
        files
            .read(path)
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
    };
    let hosted_path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let hosted = match text(&hosted_path) {
        Some(text) => HostedSettings::parse(&text).map_err(|problems| {
            anyhow!(
                "{hosted_path}: {}",
                problems
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?,
        None => HostedSettings::default(),
    };
    let project_path = project_file_path();
    let project_text =
        text(&project_path).with_context(|| format!("{project_path} is not in the project"))?;
    let project: ProjectFile =
        toml::from_str(&project_text).with_context(|| format!("reading {PROJECT_FILE}"))?;
    let lanes_path = format!("{DEFINITIONS_DIR}/{LANES_FOLDER}/{LANES_FILE}");
    let lanes_text = text(&lanes_path).unwrap_or_else(|| NO_LANES.to_string());
    let lanes = bongos_lanes_model::parse(&lanes_text)
        .map_err(|error| anyhow!("{lanes_path}: line {}: {}", error.line, error.message))?;
    let profiles_folder = format!("{DEFINITIONS_DIR}/profiles/");
    let profiles: Vec<Profile> = files
        .paths()
        .into_iter()
        .filter(|path| {
            path.strip_prefix(&profiles_folder)
                .and_then(|rest| rest.strip_suffix("/profile.toml"))
                .is_some_and(|slug| !slug.is_empty() && !slug.contains('/'))
        })
        .filter_map(|path| parsed_profile(path, &text(path)?))
        .collect();
    let triggers =
        text(&format!("{DEFINITIONS_DIR}/{TRIGGERS_DEFINITIONS_FILE}")).unwrap_or_default();
    let plan = HostedPlan::build_with_budget(&project, &hosted, &lanes, &profiles, budget)
        .map_err(PlanBuildError)?
        .with_push_branches(push_branches(&triggers))
        .with_warm_setup(warm_setup)
        .with_cache_limits(cache_limits);
    Ok((hosted, plan, project, profiles))
}

/// The project's definitions at the commit it shows, as the answers read them, with the
/// project's profiles and the current hash of each workflow of the project and shipped layers.
/// Owners known to be personal accounts are not known here: a secret missing from a repository
/// stays `unknown`. With `budget` (`github_lanes.job_budget`) the plan's caps are the derived
/// ones, so the files set up writes and the ones verify expects agree under the budget.
pub async fn load(repo: &ProjectRepo, enabled: bool, settings: PlanSettings) -> Result<Loaded> {
    load_at(repo, enabled, settings, unix_now(), None).await
}

/// [`load`] with the caller's clock and the alerts record read from the shared state, if any.
pub async fn load_at(
    repo: &ProjectRepo,
    enabled: bool,
    settings: PlanSettings,
    now: u64,
    alerts_record: Option<&bongos_hosted_model::alerts::AlertsRecord>,
) -> Result<Loaded> {
    let PlanSettings {
        budget,
        warm_setup,
        cache_limits,
        scoped_tokens,
    } = settings;
    let commit = repo.shown_commit().await?.0;
    let files = plan_files_at(repo, &commit).await?;
    let (hosted, plan, project, profiles) = hosted_and_plan_from_files(
        &files,
        PlanSettings {
            budget,
            warm_setup,
            cache_limits,
            scoped_tokens,
        },
    )?;
    // The project repository is the project's own `origin`; its owner is not known to be a person,
    // so a secret missing there stays `unknown`.
    let remote = repo
        .git()
        .run(
            &repo.location().repository,
            &["remote", "get-url", "origin"],
        )
        .await
        .ok();
    let hashes = project_workflow_hashes(repo, &commit).await;
    let fan_file_pending = if plan.has_fan_file() {
        let path = bongos_hosted_model::generate::fan_file();
        file_at(repo, &commit, &path)
            .await
            .ok()
            .flatten()
            .is_some_and(|text| bongos_hosted::github_words::fan_file_pending(&plan, &text))
    } else {
        false
    };
    let mut on_disk = std::collections::HashMap::new();
    for generated in bongos_hosted::github_words::generated_files(&plan) {
        if let Some(text) = file_at(repo, &commit, &generated.path).await.ok().flatten() {
            on_disk.insert(generated.path, text);
        }
    }
    let stale_workflows =
        bongos_hosted::github_words::stale_files(&plan, |path| on_disk.get(path).cloned());
    let options = PresenceOptions {
        call: CallOptions::default(),
        project_repository: remote.as_deref().and_then(repo_ref_of_url),
        user_owners: Default::default(),
    };
    let alerts = bongos_hosted::github_words::AlertsView::build(&hosted.alerts, alerts_record);
    // The token section lists only while `workflows.scoped_tokens` is on.
    let token_section = scoped_tokens.then(|| {
        bongos_hosted_model::requirements::token_requirements(
            &project,
            &profiles,
            &plan.kinds,
            |workflow, layer| match layer {
                "project" => hashes.get(workflow).cloned(),
                "shipped" => bongos_workflow::definitions::shipped_definition_hash(workflow),
                _ => None,
            },
        )
        .render()
    });
    Ok(Loaded {
        enabled,
        run_reporting: false,
        hosted,
        plan,
        options,
        current_hash: Box::new(move |workflow, layer| match layer {
            "project" => hashes.get(workflow).cloned(),
            "shipped" => bongos_workflow::definitions::shipped_definition_hash(workflow),
            _ => None,
        }),
        live: None,
        limits: Default::default(),
        budget: bongos_hosted::github_words::BudgetStatus {
            fan_file_pending,
            stale_workflows,
            ..Default::default()
        },
        now,
        alerts,
        held: None,
        token_section,
    })
}

/// The one fresh read `status` shows: the last pass, the last verify, every lane slot of
/// `planned` (kind and cap) and, with a `fan_cap` above 0, the fan requests with their results.
/// The word and the window both count from it, so they agree.
///
/// It also reads every task record of the plan (their notes carry the endings and the holds),
/// `hosted/pause`, `hosted/pause-cleared`, the fix queue's record when `fix_queue` names it and
/// the evidence record of each halted task's run, so [`held_view_of`] can show the held tasks and
/// the pause from the same read.
pub async fn read_status_records(
    repo: &ProjectRepo,
    planned: &[(String, u32)],
    fan_cap: u32,
    budget: bool,
    fix_queue: Option<&str>,
) -> Result<Records> {
    let keys = held_keys(repo, fix_queue).await?;
    let mut records = read_records_with_status(repo, keys, planned, fan_cap, budget).await?;
    read_held_evidence(repo, &mut records, fix_queue).await?;
    Ok(records)
}

/// The records the held view reads besides the pass record: every task record of the plan,
/// `hosted/pause`, `hosted/pause-cleared` and the fix queue's record.
async fn held_keys(repo: &ProjectRepo, fix_queue: Option<&str>) -> Result<Vec<RecordKey>> {
    let (lanes, _tree) = crate::read_modes::load_with_tree(repo.location(), usize::MAX)
        .await
        .context("reading the plan's tasks")?;
    let mut keys = status_task_keys(true, lanes.graph.walk().map(|task| task.id.clone()));
    keys.extend(
        [
            bongos_hosted::dispatch::PAUSE_RECORD,
            bongos_hosted::dispatch::PAUSE_CLEARED_RECORD,
        ]
        .map(|name| RecordKey::Hosted(name.to_string())),
    );
    keys.extend(fix_queue.map(|queue| RecordKey::Queue(queue.to_string())));
    Ok(keys)
}

/// Reads `keys` fresh, from the remote when the project has one.
async fn read_fresh_records(repo: &ProjectRepo, keys: &[RecordKey]) -> Result<Records> {
    let remote = repo
        .opened_authority()
        .and_then(|system| match system.shared() {
            SharedWrites::Remote(state) => Some(state),
            SharedWrites::InTransaction => None,
        });
    let fresh = match remote {
        Some(state) => state.read_fresh(keys).await,
        None => repo.read_fresh(keys).await,
    };
    Ok(records_of(fresh.context("reading the shared state")?))
}

/// The items of the fix queue `queue` names in `records`; `None` with no queue named, no record
/// of it or one that does not parse.
fn fix_items_in(
    records: &Records,
    queue: Option<&str>,
    retry_rounds: Option<u32>,
) -> Option<Vec<bongos_hosted::alert_needs::FixItem>> {
    let stored = records.get(&RecordKey::Queue(queue?.to_string()))?;
    fix_items_with(&stored.body, retry_rounds).ok()
}

/// The scheduled rounds `healing` allows while its retries are on: what the retry words of a held
/// task's fix are read with; none while they are off.
pub fn retry_rounds_of(healing: &bongos_hosted_model::SelfHealing) -> Option<u32> {
    healing.retries_on().then_some(healing.retry_rounds)
}

/// The held tasks and the pause of `records` (a read of [`read_status_records`] or of
/// [`held_read`]), judged against the fix queue `fix_queue` names.
pub fn held_view_of(
    records: &Records,
    fix_queue: Option<&str>,
    retry_rounds: Option<u32>,
) -> bongos_hosted::alert_needs::HeldView {
    let items = fix_items_in(records, fix_queue, retry_rounds);
    bongos_hosted::alert_needs::HeldView::from_records(records, items.as_deref())
}

/// Adds to `records` the `hosted/evidence-<run>` record of each halted task's run.
async fn read_held_evidence(
    repo: &ProjectRepo,
    records: &mut Records,
    fix_queue: Option<&str>,
) -> Result<()> {
    let items = fix_items_in(records, fix_queue, None);
    let held = bongos_hosted::alert_needs::held_tasks(records, items.as_deref());
    let keys: Vec<RecordKey> = held
        .tasks
        .iter()
        .filter_map(|task| task.run.as_ref())
        .map(|run| RecordKey::Hosted(bongos_hosted::evidence::evidence_name(&run.run_id)))
        .filter(|key| !records.contains_key(key))
        .collect();
    if !keys.is_empty() {
        records.extend(read_fresh_records(repo, &keys).await?);
    }
    Ok(())
}

/// The hosted settings of `repo` at its shown commit; the defaults when the file is missing or
/// does not parse.
async fn hosted_settings_of(repo: &ProjectRepo) -> Result<HostedSettings> {
    let commit = repo.shown_commit().await?.0;
    let hosted_path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    Ok(file_at(repo, &commit, &hosted_path)
        .await?
        .and_then(|text| HostedSettings::parse(&text).ok())
        .unwrap_or_default())
}

/// `timing.max_pause_minutes` of the hosted settings of `repo`: how old a pause may get before
/// the status calls it past the limit. Reads blocking git, so a window command runs it with
/// `background_spawn`.
pub async fn max_pause_minutes(repo: &ProjectRepo) -> Result<u32> {
    Ok(hosted_settings_of(repo).await?.timing.max_pause_minutes)
}

/// The held tasks and the pause of `repo`, from one fresh read of the shared state (never the
/// pass's cache). It reads the same records as [`read_status_records`]. The write that follows is
/// still at the version read and may lose; the caller shows that as the refusal. Its reads block
/// on the forge, so a window command runs it with `background_spawn`.
pub async fn held_read(repo: &ProjectRepo) -> Result<bongos_hosted::alert_needs::HeldView> {
    let healing = hosted_settings_of(repo).await?.self_healing;
    let queue = healing.queue.clone();
    let mut keys = held_keys(repo, queue.as_deref()).await?;
    keys.push(RecordKey::Hosted(
        bongos_hosted::dispatch::PASS_RECORD.to_string(),
    ));
    let mut records = read_fresh_records(repo, &keys).await?;
    read_held_evidence(repo, &mut records, queue.as_deref()).await?;
    Ok(held_view_of(
        &records,
        queue.as_deref(),
        retry_rounds_of(&healing),
    ))
}

/// The task record keys `status` reads for the endings: those of `ids` with self-healing on, none
/// with it off.
pub(crate) fn status_task_keys(
    self_healing: bool,
    ids: impl IntoIterator<Item = bongos_lanes_model::TaskId>,
) -> Vec<RecordKey> {
    if !self_healing {
        return Vec::new();
    }
    ids.into_iter()
        .filter_map(|id| crate::remote_claims::task_key(&id).ok())
        .collect()
}

/// Reads `keys` fresh together with what [`read_status_records`] reads.
async fn read_records_with_status(
    repo: &ProjectRepo,
    keys: Vec<RecordKey>,
    planned: &[(String, u32)],
    fan_cap: u32,
    budget: bool,
) -> Result<Records> {
    let remote = repo
        .opened_authority()
        .and_then(|system| match system.shared() {
            SharedWrites::Remote(state) => Some(state),
            SharedWrites::InTransaction => None,
        });
    match remote {
        Some(state) => {
            remote_records_with_status(state.as_ref(), keys, planned, fan_cap, budget).await
        }
        None => {
            let mut keys = keys;
            keys.extend(bongos_hosted::github_words::status_keys(
                planned,
                &Default::default(),
            ));
            let mut records = records_of(
                repo.read_fresh(&keys)
                    .await
                    .context("reading the shared state")?,
            );
            let above = keys_above_the_caps(planned, &records);
            if !above.is_empty() {
                records.extend(records_of(
                    repo.read_fresh(&above)
                        .await
                        .context("reading the shared state")?,
                ));
            }
            Ok(records)
        }
    }
}

/// Reads `keys`, the status keys of `planned` and, with a `fan_cap` above 0, the fan records
/// `state` lists, all from the remote `state`.
pub(crate) async fn remote_records_with_status(
    state: &dyn bongos_project_repo::SharedState,
    mut keys: Vec<RecordKey>,
    planned: &[(String, u32)],
    fan_cap: u32,
    budget: bool,
) -> Result<Records> {
    keys.extend(bongos_hosted::github_words::status_keys(
        planned,
        &Default::default(),
    ));
    let mut records = records_of(
        state
            .read_fresh(&keys)
            .await
            .context("reading the shared state")?,
    );
    let above = keys_above_the_caps(planned, &records);
    if !above.is_empty() {
        records.extend(records_of(
            state
                .read_fresh(&above)
                .await
                .context("reading the shared state")?,
        ));
    }
    if fan_cap == 0 && !budget {
        return Ok(records);
    }
    // The list sees the records the fresh read above mirrored.
    let fan_keys: Vec<RecordKey> = state
        .list(RecordKind::Hosted)
        .await
        .context("listing the fan records")?
        .into_iter()
        .filter(|key| {
            matches!(key, RecordKey::Hosted(name)
                if (fan_cap > 0 && bongos_hosted_model::fan::parse_record_name(name).is_some())
                    || (budget
                        && name.starts_with(bongos_hosted::github_words::RELEASED_PREFIX)))
        })
        .collect();
    if !fan_keys.is_empty() {
        let fan = state
            .read_fresh(&fan_keys)
            .await
            .context("reading the fan records")?;
        records.extend(records_of(fan));
    }
    Ok(records)
}

/// The lane keys above the caps of `planned` that a task claim in `records` names: a job above a
/// lowered cap is still read.
fn keys_above_the_caps(planned: &[(String, u32)], records: &Records) -> Vec<RecordKey> {
    let names: Vec<String> = planned.iter().map(|(name, _)| name.clone()).collect();
    let high = bongos_hosted::dispatch::high_water(records, &[], &names);
    let all = bongos_hosted::github_words::status_keys(planned, &high);
    let within = bongos_hosted::github_words::status_keys(planned, &Default::default());
    all.into_iter()
        .filter(|key| !within.contains(key))
        .collect()
}

/// The live counts of `loaded`'s plan from `records` ([`read_status_records`]).
pub fn live_counts(loaded: &Loaded, records: &Records) -> bongos_hosted::github_words::LiveCounts {
    let planned: Vec<(String, u32)> = planned_kinds(loaded);
    bongos_hosted::github_words::LiveCounts::from_records(&planned, fan_cap(loaded), records)
}

/// The `caps.fan_out` of `loaded`'s plan; 0 when the plan has no fan file.
pub fn fan_cap(loaded: &Loaded) -> u32 {
    if loaded.plan.has_fan_file() {
        loaded.plan.caps.fan_out
    } else {
        0
    }
}

/// The hosted kinds of `loaded`'s plan with their caps.
pub fn planned_kinds(loaded: &Loaded) -> Vec<(String, u32)> {
    loaded
        .plan
        .kinds
        .iter()
        .map(|kind| (kind.name.clone(), kind.cap))
        .collect()
}

/// How often and how long one forge call is tried, from `github_lanes.setup`.
pub fn api_limits(cx: &App) -> bongos_hosted::requirements_api::ApiLimits {
    GithubLanesSettings::try_get(cx).map_or_else(Default::default, |settings| {
        bongos_hosted::requirements_api::ApiLimits {
            attempts: settings.setup.api_attempts,
            timeout_seconds: settings.setup.api_timeout_seconds,
        }
    })
}
