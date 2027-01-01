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

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use ::settings::Settings as _;
use anyhow::{Context as _, Result, anyhow, bail};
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
use bongos_hosted::requirements::repo_ref_of_url;
use bongos_hosted::triggers::HostedTriggers;
use bongos_hosted::verify_job::{RunnerChecks, VerifyInput};
use bongos_hosted::watch::WatchSeams;
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::cache_paths::clone_keep_report;
use bongos_hosted_model::dispatch::{WorkClass, WorkItem};
use bongos_hosted_model::generate::{ACTIONS_API_ENV, DEFAULT_BRANCH_ENV, GITHUB_TOKEN_ENV};
use bongos_hosted_model::github_request::{GithubRoute, GithubVerb, RoutedVerb};
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_hosted_model::plan::HostedPlan;
use bongos_lanes_model::Progress;
use bongos_project_repo::{
    GithubLanesSettings, PeerIdentity, ProjectRepo, SharedWrites, StateReader,
};
use bongos_project_repo_model::Problem;
use bongos_project_repo_model::authority::{
    AuthorityRecord, LOCAL, Provenance, RecordKey, RecordKind, RetryPolicy,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_supervision_model::pass::Thresholds;
use bongos_supervision_model::watchers::Declaration;
use bongos_work_engine::pr_watch;
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow_model::FailureReason;
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};

use crate::hosted_support::{
    ClaimClass, ClaimNotes, RemoteAuthority, file_at, location, read_only_repo,
};

mod give_back;
mod hosted_hooks;
mod job_setup;
mod job_verbs;
mod pass;
mod pass_queues;
mod pass_seams;
mod plan;
mod settings;
mod view;
mod writers;

pub use give_back::{give_back, last_runs_of};
#[cfg(any(test, feature = "test-support"))]
pub use give_back::{give_back_over, record_changed_over};
#[cfg(test)]
pub use give_back::{kept_halted, write_changed_record, write_pause_on};
pub use hosted_hooks::{
    ChangedRecordsHook, HealBudgetFactory, HealingProbe, HostedSettingsObserver, ItemGiveBack,
    ItemGiveBackFactory, ItemGiveBackRequest, PassHolds, PassHoldsFactory, PassHoldsRequest,
    PassQueueNames, PassQueuesFactory, PassTriggers, PassTriggersFactory, PassTriggersRequest,
    PassWatchFactory, PassWatchRules, RunnerPreflight, RunnerVerify, StopSinkFactory,
    StopTriggersFactory, changed_records_on, heal_budget, heal_in_flight, hosted_settings_read,
    item_give_back_hook, last_hosted_settings, on_hosted_settings, pass_holds_hook,
    pass_queues_hook, pass_triggers_hook, pass_watch_hook, preflight_hook, set_changed_records,
    set_heal_budget, set_healing_probe, set_item_give_back, set_pass_holds, set_pass_queues,
    set_pass_triggers, set_pass_watch, set_runner_preflight, set_runner_verify, set_stop_sink,
    set_stop_triggers, stop_sink, stop_triggers, task_facts, verify_hook, watch_once,
};
#[cfg(test)]
pub use job_setup::{VERIFY_SANDBOX_PROBE, runner_checks, verify_alerts};
pub use job_setup::{cache_key, preflight, prepare, verify_job, warm};
pub use job_verbs::{
    cancel_check, claim_firing_verb, clear_pause, clear_pause_from_window, clear_pause_on,
    evidence_from_window, evidence_read, healing, payload_acted, pick_under_budget, planned_pick,
    read_evidence, release_from_window, release_halted_on, release_task, run_is_live,
    run_live_answer, state_is_live,
};
pub use pass::{
    AfterPass, AlertSyncCx, alerts_after_pass, dispatch, sync_alert_record, with_fix_lines,
};
pub use pass_queues::{
    HostedQueues, QueueView, assignment_item, free_fix_item, graph_with_verdicts, hosted_explain,
    queue_fixes,
};
pub use pass_seams::{
    CodeRefs, HostHealth, HostMerged, HostSeams, HostWarm, HostWatch, PassState,
    ambient_actions_options, ended_items_of, fix_items_of, health_step, records_of, watchers_step,
    workflow_repository,
};
#[cfg(any(test, feature = "test-support"))]
pub use plan::profiles_at;
pub use plan::{
    PlanBuildError, api_limits, fan_cap, fix_items_in, held_read, held_view_of, live_counts, load,
    load_at, max_pause_minutes, plan_from_files, planned_kinds, read_records_with_status,
    read_status_records,
};
#[cfg(test)]
pub use plan::{project_workflow_hashes, remote_records_with_status, status_task_keys};
pub use settings::{
    PlanSettings, fan_out_of, hosted_read_async, hosted_settings_readable, hosted_settings_shown,
    job_budget, job_budget_async, plan_settings, plan_settings_async, watch_hosted_settings,
};
#[cfg(test)]
pub use settings::{settings_of_file, settings_of_file_placed, spread_limit_of};
pub use view::{
    HostedView, desktop_hosted_view, hosted_view, hosted_view_of, hosted_view_with,
    lane_runs_listed, plan_waits, read_hosted_view, warm_runs_listed,
};
pub use writers::{
    EVIDENCE_OFF, EvidenceFlight, EvidenceSource, FORCED_EVIDENCE_WAITS, GiveBackEvidence,
    SharedEvidence, SharedWriter, begin_evidence, begin_write, evidence_input, evidence_now,
    evidence_source_of, evidence_write, kind_of_engine, process_evidence_writer, progress,
    run_write, unix_now,
};

/// The namespace of the host command and the name of the read mode.
pub const GITHUB_NAMESPACE: &str = "github";

/// What the word says while `github_lanes.enabled` is off.
pub const GITHUB_OFF: &str = "GitHub-hosted lanes are off (github_lanes.enabled)";

/// The file of the hosted settings, inside [`DEFINITIONS_DIR`].
pub const HOSTED_FILE: &str = "github/github.toml";

/// Serves the host command and the read mode `github`.
pub fn register(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(GITHUB_NAMESPACE, handler, cx);
    ReadModes::register_async(GITHUB_NAMESPACE, github_mode, cx);
}

/// The folder of `definitions/` that holds the hosted settings.
pub const HOSTED_FOLDER: &str = "github";

/// The problems of one file of the `github` folder (`path` relative to `definitions/`): the
/// hosted settings must parse and validate, each problem with its line. Other files are not read.
pub fn validate_hosted_folder(path: &std::path::Path, text: &str) -> Vec<Problem> {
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

pub fn run_reporting(cx: &App) -> bool {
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
pub fn project_file_path() -> String {
    format!("{DEFINITIONS_DIR}/{PROJECT_FILE}")
}

/// Whether the text of a project file names local authority; text that cannot be read counts as
/// local.
fn local_in_project_file(text: &str) -> bool {
    AuthorityRecord::parse_project_toml(text).map_or(true, |record| record.system == LOCAL)
}

#[cfg(test)]
mod tests {
    use super::{local_in_project_file, validate_hosted_folder};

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

/// Tells the observers what a read gave, unless it failed: a failed read keeps the last good
/// settings (an unreadable `github.toml` never empties the engine-only secrets).
pub fn hosted_settings_read_kept(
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
pub async fn triggers_text_at(repo: &ProjectRepo, commit: &str) -> String {
    definitions_text_at(repo, commit, TRIGGERS_DEFINITIONS_FILE).await
}

/// The text of the definitions file `file` (relative to [`DEFINITIONS_DIR`]) at `commit`; empty
/// when there is none or it cannot be read.
pub async fn definitions_text_at(repo: &ProjectRepo, commit: &str, file: &str) -> String {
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
pub async fn watcher_files_at(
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
pub fn lane_clone_keep(plan: &HostedPlan, repository: &str) -> Vec<String> {
    let (kept, refused) = clone_keep_report(plan, repository);
    for (path, reason) in refused {
        log::warn!("github: cache path {path:?} of repository {repository} is not kept: {reason}");
    }
    kept
}

/// The last run of a task as the give-back read it: what its stop facts are made of.
#[derive(Clone)]
pub struct LastRunRead {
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
pub fn stop_facts_of(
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
pub fn tests_scrub(cx: &App) -> Option<Scrub> {
    tests_scrub_of(run_reporting(cx), process_scrub)
}

/// [`tests_scrub`] with the setting `reporting` and the job's `scrub`, asked for only when on.
pub fn tests_scrub_of(
    reporting: bool,
    scrub: impl FnOnce() -> Result<Scrub, String>,
) -> Option<Scrub> {
    reporting.then(|| scrub().ok()).flatten()
}

/// What the scrub of an evidence record is fed: the names of the variables that hold the job's
/// secrets, the project repository, the declared code repositories and the workflow host.
/// `github prepare` sets it from the hosted plan it loads (the same settings it gives the
/// engine-only secrets from), so a tick never loads the plan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvidenceScrubSource {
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
    pub fn of(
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
    pub fn scrub(&self, value: impl Fn(&str) -> Option<String>) -> Scrub {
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

pub fn set_process_scrub_source(source: EvidenceScrubSource) {
    *process_scrub_source()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(source);
}

/// Why no evidence is written before `github prepare` set the scrub source: a record is never
/// written unscrubbed.
pub const EVIDENCE_UNSCRUBBED: &str =
    "the evidence scrub is not set up (github prepare has not run): no evidence written";

/// The scrub of `source` with the values `value` gives (the job's environment); refused while
/// there is no source, so no record is ever built without the job's secrets to scrub.
pub fn scrub_of(
    source: Option<&EvidenceScrubSource>,
    value: impl Fn(&str) -> Option<String>,
) -> Result<Scrub, String> {
    source
        .map(|source| source.scrub(value))
        .ok_or_else(|| EVIDENCE_UNSCRUBBED.to_string())
}

/// The scrub of this process's job: its source, with the values of the job's environment.
pub fn process_scrub() -> Result<Scrub, String> {
    scrub_of(
        process_scrub_source()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref(),
        |name| std::env::var(name).ok(),
    )
}

/// Lays `results` (the results the tasks' remote records carry, by task id) over `tree`, each
/// replacing the result the tree holds, and loads `lanes`' graph again when any changed. Returns
/// how many changed.
pub fn with_record_results(
    lanes: &mut crate::hosted_support::LoadedLanes,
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
        let live = crate::hosted_support::live_facts_on_disk(tree);
        if let Some(graph) = bongos_lanes_model::from_work_tree(tree, &project.slug, &live) {
            lanes.graph = graph;
        }
    }
    changed
}

/// The link of every listed branch, by its placement request and index: its job's log link, or its
/// round's run link until the job is listed.
pub fn branch_links(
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
pub fn branch_retries(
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
    pub fn caps(&self) -> &[crate::hosted_support::CapUsage] {
        &self.caps
    }

    /// Where the records were read; live when the view does not say.
    pub fn read_provenance(&self) -> Provenance {
        self.provenance.unwrap_or(Provenance::Live)
    }

    /// The held tasks, each with the claim on its ref.
    pub fn held(&self) -> &[(String, crate::hosted_support::TaskClaim)] {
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
    crate::hosted_support::HostedHalted::set(view.halted.clone(), cx);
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
pub const AGENT_PROBE_TRIES: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(10),
    std::time::Duration::from_secs(20),
    std::time::Duration::from_secs(40),
];

/// Reads the agent's health for the verify job: probes, and when the CLI did not answer
/// `--version`, probes again with the next (longer) limit of `tries`.
pub async fn agent_check(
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
pub struct RanChecks {
    sandbox: Result<String, String>,
    agent: Result<String, String>,
    clones: BTreeMap<String, Result<String, FailureReason>>,
    pushes: BTreeMap<String, Result<String, String>>,
    profile: Result<String, String>,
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
}

fn handle(payload: Value, _peer: &PeerIdentity, cx: &mut App) -> Task<Result<Value>> {
    let started = (|| {
        if !is_enabled(cx) {
            bail!(GITHUB_OFF);
        }
        let route = GithubRoute::decode(&payload)?;
        let mut args = Vec::new();
        if route.json {
            args.push("--json".to_string());
        }
        let project = HostCommands::dispatching_project(cx)
            .context("open exactly one project repository to serve this command")?;
        let repo = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
            .ok_or_else(|| anyhow!("project {project} is not open here"))?;
        Ok((route, args, repo))
    })();
    let (route, args, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    let verb = match &route.verb {
        RoutedVerb::Known(verb) => *verb,
        RoutedVerb::Unknown(_) => return run_verb(route.name().to_string(), args, repo, cx),
    };
    match verb {
        GithubVerb::Prepare => return prepare(repo, cx),
        GithubVerb::Preflight => return preflight(repo, cx),
        GithubVerb::Dispatch => return dispatch(repo, route.report, cx),
        GithubVerb::VerifyJob => {
            return match route.require_nonce() {
                Ok(nonce) => verify_job(repo, nonce, cx),
                Err(refusal) => Task::ready(Err(refusal.into())),
            };
        }
        GithubVerb::CacheKey
        | GithubVerb::CacheBudget
        | GithubVerb::CachePrune
        | GithubVerb::CachePlace
        | GithubVerb::CacheFit => {
            return match route.require_profile(verb) {
                Ok(profile) => cache_key(repo, profile, cx),
                Err(refusal) => Task::ready(Err(refusal.into())),
            };
        }
        GithubVerb::Warm => {
            return match route.require_profile(verb) {
                Ok(profile) => warm(repo, profile, cx),
                Err(refusal) => Task::ready(Err(refusal.into())),
            };
        }
        GithubVerb::GiveBack => return give_back(repo, payload, cx),
        GithubVerb::Progress => return progress(repo, payload, cx),
        GithubVerb::EvidenceWrite => return evidence_write(repo, payload, cx),
        GithubVerb::Evidence => return evidence_read(repo, payload, cx),
        GithubVerb::Healing => return healing(repo, payload, cx),
        GithubVerb::CancelCheck => return cancel_check(repo, cx),
        GithubVerb::RunLive => {
            return match route.require_run() {
                Ok(run) => Task::ready(Ok(run_live_answer(&run, cx))),
                Err(refusal) => Task::ready(Err(refusal.into())),
            };
        }
        GithubVerb::Release => return release_task(repo, payload, cx),
        GithubVerb::ClearPause => return clear_pause(repo, payload, cx),
        GithubVerb::Firing => return claim_firing_verb(repo, payload, cx),
        GithubVerb::PlannedPick => return planned_pick(repo, cx),
        GithubVerb::Branch => return crate::github_branch::branch(repo, payload, cx),
        // The word's own verbs: the command line's `run` serves them.
        _ => {}
    }
    run_verb(route.name().to_string(), args, repo, cx)
}

/// Serves a verb through the command line's `run`.
fn run_verb(
    verb: String,
    args: Vec<String>,
    repo: ProjectRepo,
    cx: &mut App,
) -> Task<Result<Value>> {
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
        loaded.held = Some(held_view_of(&records, fix_queue.as_deref()));
        loaded.budget = bongos_hosted::github_words::BudgetStatus::read(
            budget,
            now,
            &records,
            loaded.budget.fan_file_pending,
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
pub async fn push_interval_minutes(repo: &ProjectRepo, commit: &str) -> u32 {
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
