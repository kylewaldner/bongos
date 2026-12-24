//! Verify: runs the requirement graph of the active profile against this machine and reports
//! each requirement ok, failed or skipped (a requirement whose dependency failed is skipped and
//! names it).
//!
//! - Every check that touches the file system runs as a job of [`MachineFacts::run`] (a thread
//!   of its own on a real machine) and is awaited only until its deadline on the background
//!   executor: a hung mount fails that requirement "no answer from P within 500 ms" and its
//!   thread is left behind, never awaited.
//! - Verify changes nothing on the machine: the only thing it creates is the probe file of a
//!   writability check, made with `create_new` and removed at once.
//! - A secret is read into a zeroed buffer, checked for being non-empty and dropped; the report
//!   holds requirement ids, statuses and messages only, never a value.
//! - Probes and tool version commands run only from the confirmed copy of the profile (see
//!   [`crate::confirmation`]): their scripts, argv, patterns, `deep` flags and timeouts are the
//!   confirmed profile's, never master's. Before any confirmation a probe fails "not reviewed"
//!   and a tool version check is skipped "not reviewed", and nothing runs. When master's folder
//!   differs from the confirmed copy an advisory line says how many scripts changed.
//! - What an install recorded is checked too: every directory, link and file the manifest
//!   records as made (`manifest:<action id>`) and every name of an installed environment file
//!   (`variable:<scope>:<name>`). An entry an interrupted install left `started` is settled
//!   first by checking the machine; that writes the manifest, never the machine.
//! - With no active profile verify reports "no project profile is active on this machine" and
//!   passes.
//! - `deep` requirements run only in a deep verify, a deep probe under
//!   `project_profile.deep_probe_timeout_seconds`.
//! - A finished verify of an active profile replaces the project's `last-verify.toml` whole
//!   and is announced as [`ProfileEvent::VerifyFinished`]. A verify that finds no active
//!   profile before it starts (the feature is off, there is no pointer, or no lane source)
//!   answers at once and logs, stores and announces nothing: there is no verify to report.
//! - [`run`] is also what the preflight ([`crate::preflight`]) runs, with a sink it can read
//!   at its deadline.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bongos_lanes_model::LaneId;
use bongos_project_profile_model::catalog::glob_matches;
use bongos_project_profile_model::confirmation::Comparison;
use bongos_project_profile_model::confirmation::sha256_hex;
use bongos_project_profile_model::manifest::env_file_names;
use bongos_project_profile_model::requirements::{
    GB, Kind, Recorded, Requirement, SecretSource, installed,
};
use bongos_project_repo::RepositoryLocations;
use bongos_work_engine::WorkSettings;
use bongos_work_engine::repositories_engine::RepositorySource;
use chrono::{DateTime, Utc};
use futures::future::{Either, LocalBoxFuture};
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AsyncApp, BackgroundExecutor, Task};
use settings::Settings as _;

use crate::confirmation::{Ran, Scripts, run_confirmed, untrusted_text};
use crate::lane_source::{ProfileLaneSource, VerifyInputs};
use crate::machine_facts::MachineFacts;
use crate::profile_settings::ProjectProfileSettings;
use crate::profiles::{ProfileEvent, ProjectProfiles};
use crate::secrets::{Resolved, SecretReader};
use crate::store::Store;
use crate::timers::SchedulerRunner;

pub fn init(_cx: &mut App) {}

/// How long a file-system check, or a secret source, may take before it fails "no answer".
pub const CHECK_DEADLINE: Duration = Duration::from_millis(500);

/// What verify reports with no active profile.
pub const NO_PROFILE: &str = "no project profile is active on this machine";

/// The message of a probe or tool version check before a confirmation exists.
pub const NOT_REVIEWED: &str = "not reviewed: run project profile: install to review the scripts";

/// The id of the advisory line that says master's profile differs from the confirmed copy.
pub const CONFIRMATION: &str = "confirmation";

/// The id of the advisory result that says actions of the profile differ from what is installed.
pub const CHANGES_SINCE_INSTALL: &str = "changes-since-install";

/// How long a tool version command may run.
pub const TOOL_VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// The probe timeouts when the settings are not registered: `probe_timeout_seconds` and
/// `deep_probe_timeout_seconds` of the defaults.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const DEEP_PROBE_TIMEOUT: Duration = Duration::from_secs(300);

/// Which requirements a verify runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyScope {
    /// Every requirement but the deep ones.
    Fast,
    /// Every requirement.
    Deep,
    /// The requirements a lane uses, and what they depend on; not the deep ones.
    Lane(LaneId),
}

/// The outcome of one requirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ok {
        note: Option<String>,
    },
    Failed {
        message: String,
        hint: Option<String>,
    },
    /// Not checked: `because` names the requirement that failed first, or says why.
    Skipped {
        because: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequirementResult {
    pub id: String,
    pub advisory: bool,
    pub status: Status,
}

/// What a verify found: requirement ids, statuses and messages, never a secret value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyReport {
    pub scope: VerifyScope,
    /// The active profile's slug; `None` with no active profile.
    pub profile: Option<String>,
    pub results: Vec<RequirementResult>,
    /// A line about the whole run, such as [`NO_PROFILE`].
    pub note: Option<String>,
    /// When the checks finished; `None` for a report that ran no check.
    pub at: Option<DateTime<Utc>>,
}

impl VerifyReport {
    pub fn no_profile(scope: VerifyScope) -> Self {
        Self {
            scope,
            profile: None,
            results: Vec::new(),
            note: Some(NO_PROFILE.to_string()),
            at: None,
        }
    }

    /// How many results are ok, failed and skipped.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut counts = (0, 0, 0);
        for result in &self.results {
            match result.status {
                Status::Ok { .. } => counts.0 += 1,
                Status::Failed { .. } => counts.1 += 1,
                Status::Skipped { .. } => counts.2 += 1,
            }
        }
        counts
    }

    /// Whether no requirement that is not advisory failed.
    pub fn passed(&self) -> bool {
        !self
            .results
            .iter()
            .any(|result| !result.advisory && matches!(result.status, Status::Failed { .. }))
    }

    /// The result of requirement `id`.
    pub fn result(&self, id: &str) -> Option<&Status> {
        self.results
            .iter()
            .find(|result| result.id == id)
            .map(|result| &result.status)
    }
}

impl ProjectProfiles {
    /// Verifies the active profile of `project` on this machine.
    pub fn verify(&self, project: &str, scope: VerifyScope, cx: &mut App) -> Task<VerifyReport> {
        match crate::lane_source::global_source(cx) {
            Some(source) => source.verify(project, scope, cx),
            None => Task::ready(VerifyReport::no_profile(scope)),
        }
    }
}

impl ProfileLaneSource {
    /// Verifies the active profile of `project`: reads master's verified commit first, then
    /// runs the requirements `scope` selects, each lane location as it applies now.
    pub fn verify(&self, project: &str, scope: VerifyScope, cx: &mut App) -> Task<VerifyReport> {
        if !self.profiles().has_pointer(project) {
            return Task::ready(VerifyReport::no_profile(scope));
        }
        let read = self.read_master(project, cx);
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            read.await;
            // What is in memory is taken on the main thread; the store (the confirmed copy and
            // its hashing, the manifest, the install lock) is read off it, with a deadline.
            let inputs = cx.update(|cx| {
                let inputs = this.verify_inputs(&project)?;
                let folder = this
                    .master_values(&project)
                    .and_then(|(active, at)| at.folders.get(&active.slug).cloned());
                let plan = crate::changes::PlanInputs::of(&this, &project);
                Some((inputs, folder, plan, cx.background_executor().clone()))
            });
            let Some((inputs, folder, plan, executor)) = inputs else {
                let report = VerifyReport::no_profile(scope);
                return finish(this.profiles().clone(), project, report, cx).await;
            };
            let (scripts, recorded, comparison, differing, unanswered) =
                read_store(&this, &project, &inputs.slug, folder, plan, &executor).await;
            let mut requirements = trusted_requirements(&inputs, &scripts);
            requirements.extend(recorded);
            let requirements = select(requirements, &scope);
            let slug = inputs.slug;
            let profile = inputs.profile.clone();
            let checker = cx.update(|cx| this.checker(&project, scripts, cx));
            let mut results = run(requirements, &checker, cx).await;
            if !matches!(scope, VerifyScope::Lane(_)) {
                let reading = if crate::cache_facts::keyed_names(&profile).is_empty() {
                    None
                } else {
                    cx.update(|cx| crate::cache_facts::start(&project, &slug, cx))
                };
                let facts = match reading {
                    Some(reading) => Some(reading.await),
                    None => None,
                };
                results.extend(crate::cache_facts::cache_results(
                    &profile,
                    facts.as_deref(),
                ));
            }
            if let Some(message) = unanswered {
                results.push(RequirementResult {
                    id: STORE_REQUIREMENT.to_string(),
                    advisory: false,
                    status: Status::Failed {
                        message,
                        hint: Some(
                            "the drive of the app's state folder may hang; check it and verify \
                             again"
                                .to_string(),
                        ),
                    },
                });
            }
            if !matches!(scope, VerifyScope::Lane(_))
                && let Some(comparison @ Comparison::Differs { .. }) = comparison
            {
                results.push(RequirementResult {
                    id: CONFIRMATION.to_string(),
                    advisory: true,
                    status: Status::Failed {
                        message: comparison.status().unwrap_or_default(),
                        hint: Some(
                            "the confirmed copy keeps running; project profile: install shows \
                             the changes for review"
                                .to_string(),
                        ),
                    },
                });
            }
            if !matches!(scope, VerifyScope::Lane(_))
                && let Some(differing) = differing.filter(|differing| *differing > 0)
            {
                results.push(RequirementResult {
                    id: CHANGES_SINCE_INSTALL.to_string(),
                    advisory: true,
                    status: Status::Failed {
                        message: crate::install::drift_text(differing),
                        hint: Some(
                            "project profile: show changes lists them and project profile: \
                             install applies them"
                                .to_string(),
                        ),
                    },
                });
            }
            let report = VerifyReport {
                scope,
                profile: Some(slug),
                results,
                note: None,
                at: Some(this.profiles().now()),
            };
            finish(this.profiles().clone(), project, report, cx).await
        })
    }

    /// What the checks of `project` read from this machine and from the app.
    pub fn checker(&self, project: &str, scripts: Scripts, cx: &App) -> Checker {
        let repository = cx
            .try_global::<RepositoryLocations>()
            .and_then(|locations| locations.location(project))
            .map(|location| location.repository.clone());
        let repos = WorkSettings::try_get(cx)
            .map(|_| {
                RepositorySource::checked_out(cx)
                    .iter()
                    .map(|repo| (repo.name.clone(), home_path(&repo.path)))
                    .collect()
            })
            .unwrap_or_default();
        let (probe_timeout, deep_probe_timeout) = ProjectProfileSettings::try_get(cx)
            .map(|settings| (settings.probe_timeout, settings.deep_probe_timeout))
            .unwrap_or((PROBE_TIMEOUT, DEEP_PROBE_TIMEOUT));
        Checker {
            secrets: self.secret_reader(project, cx),
            repository,
            repos,
            scripts,
            probe_timeout,
            deep_probe_timeout,
            scheduler: self.scheduler(),
        }
    }
}

/// The requirements of the active profile: master's graph, but with the probes and tool
/// version checks of the confirmed profile when one is trusted (master's are kept only to say
/// "not reviewed"; they never run).
pub fn trusted_requirements(inputs: &VerifyInputs, scripts: &Scripts) -> Vec<Requirement> {
    use bongos_project_profile_model::requirements::graph;
    let runs = |requirement: &Requirement| {
        matches!(
            requirement.kind,
            Kind::Probe { .. } | Kind::ToolVersion { .. }
        )
    };
    let master = graph(&inputs.profile, &inputs.applied, &inputs.scope);
    let Scripts::Confirmed(copy) = scripts else {
        return master;
    };
    let Some(confirmed) = copy.profile() else {
        return master;
    };
    let mut out: Vec<Requirement> = master.into_iter().filter(|r| !runs(r)).collect();
    out.extend(
        graph(confirmed, &inputs.applied, &inputs.scope)
            .into_iter()
            .filter(runs),
    );
    out
}

/// How long verify waits for the store (the confirmed copy, the manifest and its lock).
pub const STORE_DEADLINE: Duration = Duration::from_secs(5);

/// The id of the result that says the store gave no answer within [`STORE_DEADLINE`].
pub const STORE_REQUIREMENT: &str = "store";

/// What verify reads of the store, off the main thread and awaited only until
/// [`STORE_DEADLINE`]: the scripts it may run, the requirements of what the install recorded,
/// how master's folder compares with the confirmed copy, and the message to report when the
/// store did not answer (then nothing of the copy runs and no recorded requirement is checked).
async fn read_store(
    source: &ProfileLaneSource,
    project: &str,
    slug: &str,
    folder: Option<Arc<bongos_project_profile_model::confirmation::Files>>,
    plan: Option<crate::changes::PlanInputs>,
    executor: &BackgroundExecutor,
) -> (
    Scripts,
    Vec<Requirement>,
    Option<Comparison>,
    Option<usize>,
    Option<String>,
) {
    let store = source.profiles().store().clone();
    let facts = source.facts();
    let (project, slug) = (project.to_string(), slug.to_string());
    let slug_for_log = slug.clone();
    let root = store.root().to_path_buf();
    let answer = within(&facts, executor, STORE_DEADLINE, &root, move |_| {
        let scripts = Scripts::read(&store, &project, &slug);
        let recorded = recorded_requirements(&store, &project, &slug);
        let comparison = folder.map(|folder| {
            crate::confirmation::compare_with_store(&store, &project, &slug, &folder)
        });
        (scripts, recorded, comparison)
    })
    .await;
    let unanswered = match answer {
        Answer::Given((scripts, recorded, comparison)) => {
            // The drift stats and hashes files: it has its own deadline, so a failure there
            // only drops the drift line.
            let differing = match plan {
                Some(plan) => {
                    let drift = within(&facts, executor, STORE_DEADLINE, &root, move |_| {
                        let changes = plan.changes();
                        changes.installed.then_some(changes.differing.len())
                    })
                    .await;
                    match drift {
                        Answer::Given(differing) => differing,
                        Answer::NoAnswer | Answer::Stopped => {
                            log::warn!("project profile: the drift of {slug_for_log} was not read");
                            None
                        }
                    }
                }
                None => None,
            };
            return (scripts, recorded, comparison, differing, None);
        }
        Answer::NoAnswer => format!(
            "no answer from the project profile store within {}",
            seconds(STORE_DEADLINE)
        ),
        Answer::Stopped => "the read of the project profile store stopped".to_string(),
    };
    (
        Scripts::Untrusted(format!("{unanswered}: nothing of the confirmed copy runs")),
        Vec::new(),
        None,
        None,
        Some(unanswered),
    )
}

/// The requirements of what the install of `slug` recorded, after settling any entry an
/// interrupted install left started. A manifest that cannot be read gives none, and says so in
/// the log.
fn recorded_requirements(store: &Store, project: &str, slug: &str) -> Vec<Requirement> {
    // An entry is settled at the time this verify looked.
    let now = chrono::Utc::now();
    if let Err(error) = crate::install::settle_started(store, project, slug, now) {
        log::warn!(
            "project profile: the install record of {slug} in {project} could not be settled: \
             {error:#}"
        );
    }
    match store.read_manifest(project, slug) {
        Ok(Some(manifest)) => installed(&manifest),
        Ok(None) => Vec::new(),
        Err(error) => {
            log::warn!(
                "project profile: the install record of {slug} in {project} cannot be read: \
                 {error:#}"
            );
            Vec::new()
        }
    }
}

/// `~` and `~/...` are the home directory.
fn home_path(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            paths::home_dir().join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(path),
    }
}

/// The requirements `scope` runs, in the graph's order.
pub fn select(requirements: Vec<Requirement>, scope: &VerifyScope) -> Vec<Requirement> {
    match scope {
        VerifyScope::Deep => requirements,
        VerifyScope::Fast => requirements.into_iter().filter(|r| !r.deep).collect(),
        VerifyScope::Lane(lane) => {
            let by_id: HashMap<&str, &Requirement> =
                requirements.iter().map(|r| (r.id.as_str(), r)).collect();
            let mut wanted: Vec<&str> = requirements
                .iter()
                .filter(|r| !r.deep && r.lanes.contains(lane))
                .map(|r| r.id.as_str())
                .collect();
            let mut at = 0;
            while at < wanted.len() {
                if let Some(requirement) = by_id.get(wanted[at]) {
                    for dependency in &requirement.depends_on {
                        if by_id.contains_key(dependency.as_str())
                            && !wanted.contains(&dependency.as_str())
                        {
                            wanted.push(dependency);
                        }
                    }
                }
                at += 1;
            }
            let wanted: Vec<String> = wanted.into_iter().map(str::to_string).collect();
            requirements
                .into_iter()
                .filter(|r| wanted.contains(&r.id))
                .collect()
        }
    }
}

/// Logs a line about a finished verify, stores a report of an active profile as the project's
/// `last-verify.toml` (whole, with `write_atomic`: of two verifies the one that ends last wins)
/// and tells the followers of [`ProjectProfiles::events`]. Neither the line nor the file holds
/// more than the report's ids, statuses and messages.
async fn finish(
    profiles: ProjectProfiles,
    project: String,
    report: VerifyReport,
    cx: &AsyncApp,
) -> VerifyReport {
    let (ok, failed, skipped) = report.counts();
    log::info!(
        "project profile: {} of {project}: {}; {ok} ok, {failed} failed, {skipped} skipped",
        crate::report::scope_title(&report.scope),
        if report.passed() { "passed" } else { "failed" },
    );
    if report.profile.is_some() {
        let stored = match crate::report::to_toml(&report) {
            Ok(text) => {
                let store = profiles.store().clone();
                let to = project.clone();
                cx.background_executor()
                    .spawn(async move { store.write_last_verify(&to, &text) })
                    .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = stored {
            log::warn!("project profile: the verify report of {project} was not stored: {error:#}");
        }
    }
    profiles.emit(ProfileEvent::VerifyFinished {
        project,
        report: report.clone(),
    });
    report
}

/// How long the probe `requirement` may run: its own `timeout_seconds`, else
/// `project_profile.deep_probe_timeout_seconds` for a deep probe (which runs only in a deep
/// verify) and `project_profile.probe_timeout_seconds` for the others. `None` for a
/// requirement that is not a probe.
pub fn probe_timeout(
    requirement: &Requirement,
    settings: &ProjectProfileSettings,
) -> Option<Duration> {
    let Kind::Probe {
        timeout_seconds, ..
    } = &requirement.kind
    else {
        return None;
    };
    Some(probe_limit(
        *timeout_seconds,
        requirement.deep,
        settings.probe_timeout,
        settings.deep_probe_timeout,
    ))
}

/// The rule of [`probe_timeout`] over plain values, which the checker holds.
fn probe_limit(
    own_seconds: Option<u32>,
    deep: bool,
    probe: Duration,
    deep_probe: Duration,
) -> Duration {
    match own_seconds {
        Some(seconds) => Duration::from_secs(u64::from(seconds)),
        None if deep => deep_probe,
        None => probe,
    }
}

/// What the checks read besides the requirement itself.
pub struct Checker {
    pub secrets: SecretReader,
    /// Where 46's record says the project's repository is.
    pub repository: Option<PathBuf>,
    /// The checkout of each code repository of 38's `work.repositories`, by name.
    pub repos: BTreeMap<String, PathBuf>,
    /// What may run of the profile's scripts.
    pub scripts: Scripts,
    /// The timeout of a probe that sets none, and of a deep one.
    pub probe_timeout: Duration,
    pub deep_probe_timeout: Duration,
    /// Where installed timers are asked about.
    pub scheduler: Arc<dyn SchedulerRunner>,
}

impl Checker {
    fn facts(&self) -> &Arc<dyn MachineFacts> {
        &self.secrets.facts
    }

    fn executor(&self) -> &BackgroundExecutor {
        &self.secrets.executor
    }

    fn deadline(&self) -> Duration {
        self.secrets.deadline
    }
}

/// The answers of a run so far, by requirement id.
pub type Sink = RefCell<HashMap<String, Status>>;

/// Runs `requirements` concurrently, each once every requirement it depends on has an answer;
/// one whose dependency failed or was skipped is skipped, naming the requirement that failed.
pub async fn run(
    requirements: Vec<Requirement>,
    checker: &Checker,
    cx: &AsyncApp,
) -> Vec<RequirementResult> {
    let sink = Sink::default();
    run_into(&requirements, checker, cx, &sink).await;
    results_of(&requirements, &sink, |_| Status::Skipped {
        because: "not checked".to_string(),
    })
}

/// [`run`], putting each answer into `sink` as it comes, so that a caller that stops waiting
/// still holds what answered.
pub async fn run_into(requirements: &[Requirement], checker: &Checker, cx: &AsyncApp, sink: &Sink) {
    let known: Vec<&str> = requirements.iter().map(|r| r.id.as_str()).collect();
    let answered = |id: &str| sink.borrow().contains_key(id);
    let mut started: HashSet<&str> = HashSet::new();
    let mut running = FuturesUnordered::new();
    loop {
        // A requirement starts as soon as what it depends on has answered, not when the
        // slowest of the others has.
        for requirement in requirements {
            let id = requirement.id.as_str();
            let ready = requirement
                .depends_on
                .iter()
                .all(|id| answered(id) || !known.contains(&id.as_str()));
            if ready && started.insert(id) {
                let skipped = skipped_by(requirement, &sink.borrow());
                running.push(async move {
                    let status = match skipped {
                        Some(because) => Status::Skipped { because },
                        None => check(requirement, checker, cx).await,
                    };
                    sink.borrow_mut().insert(requirement.id.clone(), status);
                });
            }
        }
        if running.next().await.is_none() {
            break;
        }
    }
    for requirement in requirements {
        if !started.contains(requirement.id.as_str()) {
            sink.borrow_mut().insert(
                requirement.id.clone(),
                Status::Skipped {
                    because: "its dependencies form a cycle".to_string(),
                },
            );
        }
    }
}

/// The results of `requirements` in order from what `sink` holds; `missing` answers for one
/// with no answer.
pub fn results_of(
    requirements: &[Requirement],
    sink: &Sink,
    missing: impl Fn(&Requirement) -> Status,
) -> Vec<RequirementResult> {
    let mut answers = sink.borrow_mut();
    requirements
        .iter()
        .map(|requirement| RequirementResult {
            id: requirement.id.clone(),
            advisory: requirement.advisory,
            status: answers
                .remove(&requirement.id)
                .unwrap_or_else(|| missing(requirement)),
        })
        .collect()
}

/// The requirement that failed first among the dependencies of `requirement`.
fn skipped_by(requirement: &Requirement, done: &HashMap<String, Status>) -> Option<String> {
    requirement
        .depends_on
        .iter()
        .find_map(|id| match done.get(id)? {
            Status::Failed { .. } => Some(id.clone()),
            Status::Skipped { because } => Some(because.clone()),
            Status::Ok { .. } => None,
        })
}

/// What a job sent off with a deadline gave back.
pub enum Answer<T> {
    Given(T),
    /// The deadline passed first; the job is left behind.
    NoAnswer,
    /// The job ended without an answer.
    Stopped,
}

/// Runs `job`, which touches `about`, through `facts` and waits for it until `deadline` passes
/// on `executor`. A job that never ends is not awaited.
pub async fn within<T: Send + 'static>(
    facts: &Arc<dyn MachineFacts>,
    executor: &BackgroundExecutor,
    deadline: Duration,
    about: &Path,
    job: impl FnOnce(&dyn MachineFacts) -> T + Send + 'static,
) -> Answer<T> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let job_facts = facts.clone();
    facts.run(
        about,
        Box::new(move || {
            sender.send(job(&*job_facts)).ok();
        }),
    );
    let timer = executor.timer(deadline);
    match futures::future::select(receiver, timer).await {
        Either::Left((Ok(value), _)) => Answer::Given(value),
        Either::Left((Err(_), _)) => Answer::Stopped,
        Either::Right(_) => Answer::NoAnswer,
    }
}

/// Runs a file-system check of `about` with the checker's deadline.
async fn on_disk(
    checker: &Checker,
    about: String,
    job: impl FnOnce(&dyn MachineFacts) -> Status + Send + 'static,
) -> Status {
    let hint = "a drive or mount there may hang; check it and verify again";
    on_machine(checker, about.clone(), about, hint, job).await
}

/// Runs a check that touches `about` (empty when it touches no path) with the checker's
/// deadline; a check with no answer fails naming `what`.
async fn on_machine(
    checker: &Checker,
    about: String,
    what: String,
    hint: &str,
    job: impl FnOnce(&dyn MachineFacts) -> Status + Send + 'static,
) -> Status {
    let answer = within(
        checker.facts(),
        checker.executor(),
        checker.deadline(),
        Path::new(&about),
        job,
    )
    .await;
    match answer {
        Answer::Given(status) => status,
        Answer::NoAnswer => Status::Failed {
            message: format!(
                "no answer from {what} within {} ms",
                checker.deadline().as_millis()
            ),
            hint: Some(hint.to_string()),
        },
        Answer::Stopped => Status::Failed {
            message: format!("the check of {what} stopped without an answer"),
            hint: None,
        },
    }
}

fn failed(message: String) -> Status {
    Status::Failed {
        message,
        hint: None,
    }
}

fn ok() -> Status {
    Status::Ok { note: None }
}

fn noted(note: String) -> Status {
    Status::Ok { note: Some(note) }
}

fn gigabytes(bytes: u64) -> u64 {
    bytes / GB
}

/// Runs the check of one requirement.
fn check<'a>(
    requirement: &'a Requirement,
    checker: &'a Checker,
    cx: &'a AsyncApp,
) -> LocalBoxFuture<'a, Status> {
    match requirement.kind.clone() {
        Kind::Machine {
            host,
            os,
            drive_labels,
        } => on_machine(
            checker,
            String::new(),
            "the machine's host, os and drive labels".to_string(),
            "the system may be slow to answer; verify again",
            move |facts| check_machine(facts, host, os, drive_labels),
        )
        .boxed_local(),
        Kind::Drive {
            name,
            mount,
            role,
            hint,
        } => on_disk(checker, mount.clone(), move |facts| {
            if is_mounted(facts, Path::new(&mount)) {
                return noted(format!("mounted at {mount}"));
            }
            let role = role
                .map(|role| format!(" (role: {role})"))
                .unwrap_or_default();
            Status::Failed {
                message: format!("drive '{name}'{role} is not mounted at {mount}"),
                hint,
            }
        })
        .boxed_local(),
        Kind::DriveLabel { mount, label, .. } => on_disk(checker, mount.clone(), move |facts| {
            check_label(facts, &mount, &label)
        })
        .boxed_local(),
        Kind::OnDrive {
            path, drive, mount, ..
        } => on_disk(checker, path.clone(), move |facts| {
            let drive_device = facts.device(Path::new(&mount));
            let here = Path::new(&path)
                .ancestors()
                .find_map(|ancestor| facts.device(ancestor).ok());
            match (drive_device, here) {
                (Ok(drive_device), Some(here)) if drive_device == here => ok(),
                _ => failed(format!("{path} is not on drive '{drive}'")),
            }
        })
        .boxed_local(),
        Kind::Exists { path, .. } => {
            on_disk(checker, path.clone(), move |_| {
                match std::fs::metadata(&path) {
                    Ok(metadata) if metadata.is_dir() => ok(),
                    Ok(_) => failed(format!("{path} is not a directory")),
                    Err(_) => failed(format!("{path} does not exist")),
                }
            })
            .boxed_local()
        }
        Kind::Writable { path, .. } => on_disk(checker, path.clone(), move |_| {
            if probe_writable(Path::new(&path)) {
                ok()
            } else {
                failed(format!("{path} is not writable"))
            }
        })
        .boxed_local(),
        Kind::Link { path, target, .. } => {
            on_disk(checker, path.clone(), move |_| check_link(&path, &target)).boxed_local()
        }
        Kind::FreeDrive {
            name,
            mount,
            floor_bytes,
        } => on_disk(checker, mount.clone(), move |facts| {
            check_free(facts, &mount, floor_bytes, &format!("drive '{name}'"))
        })
        .boxed_local(),
        Kind::FreeLocation {
            path, floor_bytes, ..
        } => on_disk(checker, path.clone(), move |facts| {
            check_free(facts, &path, floor_bytes, &path)
        })
        .boxed_local(),
        Kind::Length { path, limit, .. } => {
            let length = path.len() as u64;
            futures::future::ready(if length > limit {
                failed(format!("{path} is {length} bytes; the limit is {limit}"))
            } else {
                ok()
            })
            .boxed_local()
        }
        Kind::Separate { locations } => {
            let about = locations
                .first()
                .map(|(_, path)| path.clone())
                .unwrap_or_default();
            on_disk(checker, about, move |_| check_separate(&locations)).boxed_local()
        }
        Kind::Tool { name, hint } => on_machine(
            checker,
            String::new(),
            format!("the PATH lookup of tool '{name}'"),
            "a folder on PATH may be on a drive that hangs; check it and verify again",
            move |facts| {
                if facts.which(&name) {
                    ok()
                } else {
                    Status::Failed {
                        message: format!("tool '{name}' not found on PATH"),
                        hint,
                    }
                }
            },
        )
        .boxed_local(),
        Kind::ToolVersion { name } => check_tool_version(checker, name).boxed_local(),
        Kind::Probe {
            script,
            timeout_seconds,
        } => {
            let timeout = probe_limit(
                timeout_seconds,
                requirement.deep,
                checker.probe_timeout,
                checker.deep_probe_timeout,
            );
            check_probe(checker, script, timeout).boxed_local()
        }
        Kind::Secret {
            name,
            sources,
            logged_out,
        } => async move {
            let resolved = checker.secrets.resolve(&name, &sources, cx).await;
            match resolved {
                Resolved::Found { value, source } => {
                    // The value is only checked for being there; it is dropped (and zeroed)
                    // here.
                    drop(value);
                    let session_only = matches!(source, SecretSource::Env | SecretSource::Keychain);
                    if logged_out && session_only && checker.facts().os() == "linux" {
                        failed(format!(
                            "secret '{name}' resolves only from your session; the timer cannot \
                             see it while you are logged out"
                        ))
                    } else {
                        noted(format!("resolves from the {}", source.label()))
                    }
                }
                Resolved::Missing { tried } => Status::Failed {
                    message: format!(
                        "secret '{name}' does not resolve (looked in: {})",
                        tried.join(", ")
                    ),
                    hint: None,
                },
            }
        }
        .boxed_local(),
        Kind::Repository { expected } => {
            let actual = checker.repository.clone();
            on_disk(checker, expected.clone(), move |_| match actual {
                Some(actual) if same_place(&actual, Path::new(&expected)) => ok(),
                Some(actual) => failed(format!(
                    "repository is at {}; the project profile expects {expected}",
                    actual.display()
                )),
                None => failed(format!(
                    "the repository's place is not recorded on this machine; the project \
                     profile expects {expected}"
                )),
            })
            .boxed_local()
        }
        Kind::Repo { name, expected } => {
            let actual = checker.repos.get(&name).cloned();
            on_disk(checker, expected.clone(), move |_| match actual {
                Some(actual) if same_place(&actual, Path::new(&expected)) => ok(),
                Some(actual) => failed(format!(
                    "repository {name} is at {}; the project profile expects {expected}",
                    actual.display()
                )),
                None => failed(format!(
                    "repository {name} is not in work.repositories; the project profile \
                     expects {expected}"
                )),
            })
            .boxed_local()
        }
        Kind::Manifest { recorded, .. } => {
            let about = recorded
                .first()
                .map(|recorded| match recorded {
                    Recorded::Directory { path }
                    | Recorded::Link { path, .. }
                    | Recorded::File { path, .. } => path.clone(),
                })
                .unwrap_or_default();
            on_disk(checker, about, move |_| check_recorded(&recorded)).boxed_local()
        }
        Kind::Variable { scope, name, file } => on_disk(checker, file.clone(), move |_| {
            let holds = std::fs::read_to_string(&file)
                .is_ok_and(|text| env_file_names(&text).contains(&name));
            if holds {
                ok()
            } else {
                failed(format!(
                    "variable {name} is missing from the environment file for {scope}"
                ))
            }
        })
        .boxed_local(),
        Kind::Timer { record, .. } => {
            let runner = checker.scheduler.clone();
            let about = record
                .files
                .first()
                .map(|file| file.path.clone())
                .unwrap_or_default();
            on_disk(checker, about, move |_| {
                match crate::timers::check(&record, &*runner) {
                    Ok(Some(note)) => noted(note),
                    Ok(None) => ok(),
                    Err(message) => failed(message),
                }
            })
            .boxed_local()
        }
        Kind::Unexpandable { what, error } => {
            futures::future::ready(failed(format!("{what}: {error}"))).boxed_local()
        }
    }
}

/// A probe of the confirmed copy: run from its folder, its first output line the message.
async fn check_probe(checker: &Checker, script: String, timeout: Duration) -> Status {
    let copy = match &checker.scripts {
        Scripts::NotReviewed => {
            return Status::Failed {
                message: NOT_REVIEWED.to_string(),
                hint: Some("project profile: install shows them for review".to_string()),
            };
        }
        Scripts::Untrusted(message) => return failed(message.clone()),
        Scripts::Confirmed(copy) => copy.clone(),
    };
    let program = match copy.trusted(&script) {
        Ok(program) => program,
        Err(why) => return failed(format!("probe {script} {}", untrusted_text(&why))),
    };
    match run_confirmed(program, Vec::new(), copy.dir().to_path_buf(), timeout).await {
        Ran::Exited {
            success: true,
            first_line,
            ..
        } => Status::Ok { note: first_line },
        Ran::Exited {
            first_line: Some(line),
            ..
        } => failed(line),
        Ran::Exited { code, .. } => failed(format!("probe {script} failed{}", exit_code(code))),
        Ran::TimedOut { .. } => failed(format!(
            "probe {script} did not finish within {}",
            seconds(timeout)
        )),
        Ran::CouldNotStart(error) => failed(format!("probe {script} could not start: {error}")),
    }
}

/// A tool version command of the confirmed profile, its first line against its pattern.
async fn check_tool_version(checker: &Checker, name: String) -> Status {
    let copy = match &checker.scripts {
        Scripts::NotReviewed => {
            return Status::Skipped {
                because: NOT_REVIEWED.to_string(),
            };
        }
        Scripts::Untrusted(message) => return failed(message.clone()),
        Scripts::Confirmed(copy) => copy.clone(),
    };
    let Some(tool) = copy
        .profile()
        .and_then(|profile| profile.tools.get(&name))
        .cloned()
    else {
        return failed(format!("tool '{name}' is not in the confirmed copy"));
    };
    let Some((program, args)) = tool.version.split_first() else {
        return failed(format!(
            "tool '{name}' has no version command in the confirmed copy"
        ));
    };
    // A program named by a path inside the profile folder runs only from the confirmed copy
    // with the recorded bytes; a bare name is looked up on PATH and an absolute path is the
    // machine's own tool.
    let program = if program.contains('/') && !program.starts_with('/') {
        match copy.trusted(program) {
            Ok(path) => path,
            Err(why) => {
                return failed(format!(
                    "tool '{name}' version command {program} {}",
                    untrusted_text(&why)
                ));
            }
        }
    } else {
        PathBuf::from(program)
    };
    let ran = run_confirmed(
        program,
        args.to_vec(),
        copy.dir().to_path_buf(),
        TOOL_VERSION_TIMEOUT,
    )
    .await;
    match ran {
        Ran::Exited {
            success: true,
            first_line,
            ..
        } => {
            let line = first_line.unwrap_or_default();
            let Some(pattern) = &tool.pattern else {
                return noted(line);
            };
            match regex::Regex::new(pattern) {
                Ok(pattern) if pattern.is_match(&line) => noted(line),
                Ok(_) => failed(format!(
                    "tool '{name}' version output did not match: {line}"
                )),
                Err(error) => failed(format!(
                    "tool '{name}' version pattern does not parse: {error}"
                )),
            }
        }
        Ran::Exited { code, .. } => failed(format!(
            "tool '{name}' version command failed{}",
            exit_code(code)
        )),
        Ran::TimedOut { .. } => failed(format!(
            "tool '{name}' version command did not finish within {}",
            seconds(TOOL_VERSION_TIMEOUT)
        )),
        Ran::CouldNotStart(error) => failed(format!(
            "tool '{name}' version command could not start: {error}"
        )),
    }
}

fn exit_code(code: Option<i32>) -> String {
    match code {
        Some(code) => format!(" (exit code {code})"),
        None => " (stopped by a signal)".to_string(),
    }
}

fn seconds(duration: Duration) -> String {
    if duration.subsec_millis() == 0 {
        format!("{} s", duration.as_secs())
    } else {
        format!("{} ms", duration.as_millis())
    }
}

fn check_machine(
    facts: &dyn MachineFacts,
    host: Option<String>,
    os: Option<String>,
    drive_labels: Vec<String>,
) -> Status {
    let mut problems = Vec::new();
    if let Some(pattern) = host {
        let here = facts.host_name();
        if !glob_matches(&pattern, &here) {
            problems.push(format!(
                "project profile expects host {pattern}; this is {here}"
            ));
        }
    }
    if let Some(os) = os {
        let here = facts.os();
        if !os.eq_ignore_ascii_case(&here) {
            problems.push(format!("project profile expects os {os}; this is {here}"));
        }
    }
    if !drive_labels.is_empty() {
        let present = facts.labels();
        for label in drive_labels {
            if !present.contains(&label) {
                problems.push(format!(
                    "project profile expects a drive labeled {label}; none is present"
                ));
            }
        }
    }
    if problems.is_empty() {
        ok()
    } else {
        failed(problems.join("; "))
    }
}

/// Whether `mount` is a mount point of the mount table and on a device other than its
/// parent's: an unmounted mount point is an empty folder, so the path alone proves nothing.
pub fn is_mounted(facts: &dyn MachineFacts, mount: &Path) -> bool {
    let real = mount.canonicalize().unwrap_or_else(|_| mount.to_path_buf());
    let listed = facts
        .mount_points()
        .is_ok_and(|points| points.contains(&real));
    if !listed {
        return false;
    }
    match real.parent() {
        Some(parent) => match (facts.device(&real), facts.device(parent)) {
            (Ok(device), Ok(parent)) => device != parent,
            _ => false,
        },
        None => true,
    }
}

fn check_label(facts: &dyn MachineFacts, mount: &str, label: &str) -> Status {
    let os = facts.os();
    // Removable volumes of macOS are mounted under a folder named `Volumes` at the root.
    let on_volumes = Path::new(mount)
        .components()
        .nth(1)
        .is_some_and(|folder| folder.as_os_str() == "Volumes");
    if os == "macos" && !on_volumes {
        return Status::Skipped {
            because: "label check needs a /Volumes mount on macOS".to_string(),
        };
    }
    if os != "linux" && os != "macos" {
        return Status::Skipped {
            because: format!("label check is not available on {os}"),
        };
    }
    match facts.label_of(Path::new(mount)) {
        Ok(Some(found)) if found == label => ok(),
        Ok(Some(found)) => failed(format!(
            "drive at {mount} has label {found}, expected {label}"
        )),
        Ok(None) | Err(_) => failed(format!("drive at {mount} has no label, expected {label}")),
    }
}

/// Whether everything an install recorded as made is still there as recorded.
fn check_recorded(recorded: &[Recorded]) -> Status {
    let mut problems = Vec::new();
    for recorded in recorded {
        match recorded {
            Recorded::Directory { path } => {
                if !Path::new(path).is_dir() {
                    problems.push(format!(
                        "directory {path} is recorded as installed and is gone"
                    ));
                }
            }
            Recorded::Link { path, target } => match std::fs::read_link(path) {
                Ok(found) if found == Path::new(target) => {}
                Ok(found) => problems.push(format!(
                    "link {path} is recorded as installed to {target} and points to {}",
                    found.display()
                )),
                Err(_) => {
                    problems.push(format!("link {path} is recorded as installed and is gone"))
                }
            },
            Recorded::File { path, sha256 } => match std::fs::read(path) {
                Ok(bytes) if sha256_hex(&bytes) == *sha256 => {}
                Ok(_) => problems.push(format!(
                    "file {path} is recorded as installed and was changed since"
                )),
                Err(_) => {
                    problems.push(format!("file {path} is recorded as installed and is gone"))
                }
            },
        }
    }
    if problems.is_empty() {
        ok()
    } else {
        failed(problems.join("; "))
    }
}

fn check_link(path: &str, target: &str) -> Status {
    match std::fs::symlink_metadata(path) {
        Err(_) => failed(format!("{path} is missing")),
        Ok(metadata) if !metadata.file_type().is_symlink() => failed(format!(
            "{path} is not a link; expected it to point to {target}"
        )),
        Ok(_) => match std::fs::read_link(path) {
            Ok(found) if found == Path::new(target) => ok(),
            Ok(found) => failed(format!(
                "{path} points to {}, expected {target}",
                found.display()
            )),
            Err(_) => failed(format!("{path} is missing")),
        },
    }
}

fn check_free(facts: &dyn MachineFacts, path: &str, floor_bytes: u64, what: &str) -> Status {
    match facts.free_bytes(Path::new(path)) {
        Ok(Some(free)) if free >= floor_bytes => noted(format!("{} GB free", gigabytes(free))),
        Ok(Some(free)) => failed(format!(
            "{what} has {} GB free; floor is {} GB",
            gigabytes(free),
            gigabytes(floor_bytes)
        )),
        Ok(None) => noted("free space cannot be told".to_string()),
        Err(_) => failed(format!("the free space of {path} cannot be read")),
    }
}

fn check_separate(locations: &[(String, String)]) -> Status {
    let real: Vec<(&str, &str, PathBuf)> = locations
        .iter()
        .map(|(name, path)| (name.as_str(), path.as_str(), real_path(Path::new(path))))
        .collect();
    let mut problems = Vec::new();
    for (at, (name, path, real_a)) in real.iter().enumerate() {
        for (other, other_path, real_b) in &real[at + 1..] {
            if real_a == real_b {
                problems.push(format!(
                    "locations '{name}' and '{other}' are the same place, {path}"
                ));
            } else if real_a.starts_with(real_b) {
                problems.push(format!(
                    "location '{name}' is inside location '{other}' at {other_path}"
                ));
            } else if real_b.starts_with(real_a) {
                problems.push(format!(
                    "location '{other}' is inside location '{name}' at {path}"
                ));
            }
        }
    }
    if problems.is_empty() {
        ok()
    } else {
        failed(problems.join("; "))
    }
}

/// The real path of `path`: its nearest existing ancestor resolved, the rest appended.
fn real_path(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            let mut out = real;
            for component in rest.iter().rev() {
                out.push(component);
            }
            return out;
        }
        match (at.file_name(), at.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => return normalized(path),
        }
    }
}

/// `path` with `.` dropped and `..` applied, without reading the disk.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn same_place(a: &Path, b: &Path) -> bool {
    real_path(a) == real_path(b)
}

/// Makes each probe file name unique in the process.
static PROBES: AtomicU64 = AtomicU64::new(0);

/// Whether a file can be made in `folder`: a probe file is made with `create_new` and removed
/// at once.
fn probe_writable(folder: &Path) -> bool {
    for _ in 0..8 {
        let probe = folder.join(format!(
            ".bongos-verify-{}-{}",
            std::process::id(),
            PROBES.fetch_add(1, Ordering::SeqCst)
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                if let Err(error) = std::fs::remove_file(&probe) {
                    log::warn!(
                        "project profile: the probe file {} could not be removed: {error}",
                        probe.display()
                    );
                }
                return true;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}
