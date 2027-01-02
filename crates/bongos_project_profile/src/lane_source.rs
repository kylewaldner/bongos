//! The lane values of the active profile, as 48's [`LaneProfileSource`]: the count of each lane
//! kind, a lane's environment edits and its disk floors, each read at the right commit and never
//! from a working copy.
//!
//! - A job's values (`env`, `floor`) come from the profile at the commit the lane's job is pinned
//!   to (its `definition_commit`), so a lane kept on an older commit keeps that commit's values
//!   while a lane on master gets the new ones. A lane with no job reads master.
//! - Lane counts come from the profile at the lane-table commit the dispatcher adopted, so a
//!   count moves only when the dispatcher adopts the commit that changed it; with no running
//!   dispatcher they come from master.
//! - Master is the project's verified commit, read again on every new one; when a lane count
//!   changes with it, the dispatchers are told at once and apply it at each lane's next job
//!   boundary.
//!
//! A commit not read yet, or whose read failed, gives no job values: a lane never gets another
//! commit's environment or floors. Its `verify_lane` reads the job's commit before the job is
//! prepared, so a job normally finds its commit read; when the commit or the lanes' state cannot
//! be read, `verify_lane` fails and the lane waits for its next check. While a newly adopted
//! commit is still being read, counts keep answering from the commit they were last read at, and
//! move once it is read.
//!
//! The worktree root is read from master at each call, not from a lane's commit: a new root
//! applies to trees created afterwards. Lane locations are stop-first: they answer from the
//! lane's applied row ([`crate::applied`]), which the writer moves to master's only once the
//! lane is stopped, never from master directly. `verify_dispatcher` and `verify_lane` check the
//! machine through [`crate::preflight`] once the commits are read.
//!
//! A variable backed by a secret is answered from the writer's secret cache: the writer
//! resolves every secret a live variable references at `started` and on every new verified
//! commit, into memory only (zeroed on drop), and drops them on `drain`. A secret not in the
//! cache sets no value.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use bongos_hosted_model::parts::{Gate, Gated};
use bongos_lanes::{
    LANES_NAMESPACE, LaneProfileSource, LaneProfiles, Problem, WriterParticipant,
    WriterParticipants,
};
use bongos_lanes_model::{EnvEdit, LaneId};
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::requirements::{
    Applied, SecretSource, live_secret_names, scope_covers, secret_sources,
};
use bongos_project_profile_model::tokens::{TokenScope, expand};
use bongos_project_repo::{RepoEvent, StateEvent};
use bongos_registry::LocalSlot;
use bongos_work_engine::project_repos::OpenProjectRepos;
use credentials_provider::CredentialsProvider;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Global, Task};

use crate::applied::{self, AppliedLane, AppliedProject, AppliedRows, Master};
use crate::commits::{At, CommitProfiles, OpenRepos, ProfileCommits, ProfileRepos, RepoMaster};
use crate::confirmation::Scripts;
use crate::engine_only::EngineOnlySecrets;
use crate::lane_values::{MachineTokens, ProfileAt};
use crate::machine_facts::{MachineFacts, RealFacts};
use crate::preflight::{
    PreflightScope, RealRunnerInstaller, RunnerInstaller, RunnerInstalls, RunnerPlan,
};
use crate::profiles::{ActiveProfile, ProjectProfiles};
use crate::secrets::{Resolved, SecretCache, SecretReader, SecretValue};
use crate::timers::{RealRunner, SchedulerRunner};
use crate::verify::CHECK_DEADLINE;

/// Every registration point of the project profile, held by one global that [`init`] fills.
#[derive(Default)]
pub struct ProfileExtensions {
    /// The lane source of the app, kept from `init` on.
    pub lane_source: LocalSlot<ProfileLaneSource>,
    /// Whether the lane source was registered with 48 yet.
    registered: bool,
}

impl Global for ProfileExtensions {}

impl ProfileExtensions {
    /// Runs `update` on the global, creating it first when nothing did yet.
    pub fn update<R>(cx: &mut App, update: impl FnOnce(&mut Self) -> R) -> R {
        update(cx.default_global::<Self>())
    }

    /// The global, when [`init`] or a test created it.
    pub fn try_read(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }
}

/// Makes master's profiles come from the repositories open in this process, read at their
/// verified commits, and keeps the lane source ready for [`register`].
pub fn init(cx: &mut App) {
    let Some(profiles) = ProjectProfiles::try_global(cx).cloned() else {
        return;
    };
    let repos = Arc::new(OpenRepos::new(OpenProjectRepos::global(cx)));
    let commits = ProfileCommits::new(repos);
    profiles.set_master(Arc::new(RepoMaster::new(commits.clone())));
    let source = ProfileLaneSource::new(profiles, commits, machine_tokens());
    hosted_hooks(&source, cx);
    ProfileExtensions::update(cx, |extensions| {
        extensions.lane_source.set(Rc::new(source));
        extensions.registered = false;
    });
    if crate::is_registered(cx) {
        register(cx);
    }
}

/// The runner preflight of `github preflight` for `project`: the dispatcher's (the profile's
/// install actions on a runner, then verify); [`preflight_text`] is the text of its problems.
/// Off while [`init`] set no lane source.
pub fn runner_preflight(project: &str, cx: &mut App) -> Gated<Task<Result<(), Vec<Problem>>>> {
    match global_source(cx) {
        Some(source) => Gated::On(source.preflight(project, PreflightScope::Dispatcher, cx)),
        None => Gated::Off(Gate::NoProfiles),
    }
}

/// The text a failed runner preflight answers: its problems' messages, joined by "; ".
pub fn preflight_text(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|problem| problem.message.clone())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Gives the hosted lanes' `github prepare` and `github verify-job` what this crate owns: the
/// engine-only secrets follow the hosted settings each time they change, and the verify job's
/// profile check.
fn hosted_hooks(source: &ProfileLaneSource, cx: &mut App) {
    let engine_only = source.clone();
    let wiring = bongos_workflow::extensions::EngineExtensions::update(cx, |extensions| {
        extensions.wiring.clone()
    });
    bongos_lanes::github_host::on_hosted_settings(
        std::rc::Rc::new(move |settings, _cx| {
            let registry = EngineOnlySecrets::from_hosted(settings);
            // A `wait` node's `with.env` is refused the same names.
            wiring.set_engine_only_secrets(registry.names().map(str::to_string));
            engine_only.set_engine_only(registry);
        }),
        cx,
    );
    // The verify job's profile check: the dispatcher's preflight (the install actions, then the
    // fast set), then the deep verify; a required requirement that fails fails it.
    let verify = source.clone();
    bongos_lanes::github_host::set_runner_verify(
        std::rc::Rc::new(move |project, cx| verify.runner_verify(project, cx)),
        cx,
    );
}

/// A lane source that reads `repo`, a repository opened for reading only, in place of the
/// repositories open in the process: what the command line runs against. It is not the app's
/// source and registers nothing.
pub fn read_source(repo: bongos_project_repo::ProjectRepo, cx: &App) -> Option<ProfileLaneSource> {
    let profiles = ProjectProfiles::try_global(cx)?.clone();
    let commits = ProfileCommits::new(Arc::new(OpenRepos::fixed(repo)));
    profiles.set_master(Arc::new(RepoMaster::new(commits.clone())));
    Some(ProfileLaneSource::new(profiles, commits, machine_tokens()))
}

/// Registers the lane source with 48 and the writer participant that keeps master read. Called
/// once the feature is on; a second call does nothing.
pub fn register(cx: &mut App) {
    let Some(extensions) = ProfileExtensions::try_read(cx) else {
        return;
    };
    if extensions.registered {
        return;
    }
    let Some(source) = extensions.lane_source.get() else {
        return;
    };
    ProfileExtensions::update(cx, |extensions| extensions.registered = true);
    source.register(cx);
}

/// Makes `source` the app's lane source, as [`init`] does, for the tests of what asks for it.
#[cfg(test)]
pub fn set_global_source(source: ProfileLaneSource, cx: &mut App) {
    ProfileExtensions::update(cx, |extensions| {
        extensions.lane_source.set(Rc::new(source));
        extensions.registered = true;
    });
}

/// The lane source of the app, when [`init`] ran.
pub fn global_source(cx: &App) -> Option<ProfileLaneSource> {
    ProfileExtensions::try_read(cx)?
        .lane_source
        .get()
        .map(|source| (*source).clone())
}

fn machine_tokens() -> MachineTokens {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|name| name.trim().to_string())
        .ok()
        .filter(|name| !name.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    MachineTokens {
        home: paths::home_dir().to_string_lossy().into_owned(),
        host,
    }
}

/// The active profile's lane values. Cloning shares it.
#[derive(Clone)]
pub struct ProfileLaneSource(Arc<Shared>);

struct Shared {
    profiles: ProjectProfiles,
    commits: Arc<ProfileCommits>,
    machine: MachineTokens,
    /// The projects whose repository events are followed.
    watched: Mutex<BTreeSet<String>>,
    /// The applied rows of each project this process is the writer of, from its `started` to
    /// its `drain`; a project in the map is one whose rows the writer keeps up to date.
    applied: Mutex<HashMap<String, Option<AppliedRows>>>,
    /// The secrets a live variable references, resolved by the writer of each project it
    /// keeps the applied rows of, in memory only.
    secrets: SecretCache,
    /// What verify and the secret sources ask of the machine.
    facts: RwLock<Arc<dyn MachineFacts>>,
    /// The keychain; `None` is the app's.
    credentials: RwLock<Option<Arc<dyn CredentialsProvider>>>,
    /// What verify asks of the scheduler that holds the installed timers.
    scheduler: RwLock<Arc<dyn SchedulerRunner>>,
    /// The secrets no variable may be bound to; empty unless the project is hosted.
    engine_only: RwLock<EngineOnlySecrets>,
    /// The label of this participant among the profile's `[runner]` labels; `None` has none.
    runner_label: RwLock<Option<String>>,
    /// Whether this process runs on a hosted runner: with no pointer there, the profile whose
    /// `[runner]` labels hold the runner label is the active one.
    hosted: AtomicBool,
    /// What runs a runner's install actions before its verify.
    installer: RwLock<Arc<dyn RunnerInstaller>>,
    /// The runner installs of this process: the ones that succeeded and the ones running.
    runner_installs: Mutex<RunnerInstalls>,
}

/// What a verify of one project runs over: the active profile at master and the lane
/// locations as they apply now.
pub struct VerifyInputs {
    pub slug: String,
    pub profile: Arc<Profile>,
    pub scope: TokenScope,
    pub applied: Applied,
}

impl ProfileLaneSource {
    pub fn new(
        profiles: ProjectProfiles,
        commits: Arc<ProfileCommits>,
        machine: MachineTokens,
    ) -> Self {
        let this = Self(Arc::new(Shared {
            profiles: profiles.clone(),
            commits,
            machine,
            watched: Mutex::new(BTreeSet::new()),
            applied: Mutex::new(HashMap::new()),
            secrets: SecretCache::default(),
            facts: RwLock::new(Arc::new(RealFacts)),
            credentials: RwLock::new(None),
            scheduler: RwLock::new(Arc::new(RealRunner)),
            engine_only: RwLock::new(EngineOnlySecrets::default()),
            runner_label: RwLock::new(None),
            hosted: AtomicBool::new(false),
            installer: RwLock::new(Arc::new(RealRunnerInstaller)),
            runner_installs: Mutex::new(RunnerInstalls::default()),
        }));
        // The profiles answer the environment facts from this source; a weak reference, as
        // this source holds the profiles.
        let weak = Arc::downgrade(&this.0);
        profiles.set_effective(Arc::new(move |project: &str| {
            Self(weak.upgrade()?).verify_inputs(project)
        }));
        this
    }

    /// Makes verify and the secret sources ask `facts` and `credentials` (the keychain) in
    /// place of the machine's.
    pub fn set_machine(
        &self,
        facts: Arc<dyn MachineFacts>,
        credentials: Option<Arc<dyn CredentialsProvider>>,
    ) {
        *self.0.facts.write().unwrap_or_else(|e| e.into_inner()) = facts;
        *self
            .0
            .credentials
            .write()
            .unwrap_or_else(|e| e.into_inner()) = credentials;
    }

    /// Makes verify ask `runner` about installed timers in place of the real scheduler.
    pub fn set_scheduler(&self, runner: Arc<dyn SchedulerRunner>) {
        *self.0.scheduler.write().unwrap_or_else(|e| e.into_inner()) = runner;
    }

    /// Sets the secrets no variable may be bound to (see [`EngineOnlySecrets`]); a variable
    /// bound to one gives no value and fails the node it would reach.
    pub fn set_engine_only(&self, engine_only: EngineOnlySecrets) {
        *self
            .0
            .engine_only
            .write()
            .unwrap_or_else(|e| e.into_inner()) = engine_only;
    }

    /// The secrets no variable may be bound to.
    pub fn engine_only(&self) -> EngineOnlySecrets {
        self.0
            .engine_only
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sets the label of this participant among the runners of the active profile.
    pub fn set_runner_label(&self, label: Option<String>) {
        *self
            .0
            .runner_label
            .write()
            .unwrap_or_else(|e| e.into_inner()) = label;
    }

    /// Makes a runner's install actions run through `installer` in place of the real one.
    pub fn set_installer(&self, installer: Arc<dyn RunnerInstaller>) {
        *self.0.installer.write().unwrap_or_else(|e| e.into_inner()) = installer;
    }

    pub fn installer(&self) -> Arc<dyn RunnerInstaller> {
        self.0
            .installer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The runner installs of this process; never held across an await.
    pub fn runner_installs(&self) -> std::sync::MutexGuard<'_, RunnerInstalls> {
        self.0
            .runner_installs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// What this participant runs for the active profile of `project`: its install actions, then
    /// verify, when its runner label is one of the profile's `[runner]` labels; nothing otherwise
    /// and with no active profile read.
    pub fn runner_plan(&self, project: &str) -> RunnerPlan {
        match self.verify_inputs(project) {
            Some(inputs) => self.plan_for(&inputs.profile),
            None => RunnerPlan::default(),
        }
    }

    /// The plan of this participant for `profile`.
    pub fn plan_for(&self, profile: &Profile) -> RunnerPlan {
        let label = self.runner_label();
        RunnerPlan::for_participant(profile, label.as_deref())
    }

    fn runner_label(&self) -> Option<String> {
        self.0
            .runner_label
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sets whether this process runs on a hosted runner, where a project with no pointer
    /// takes the profile whose `[runner]` labels hold the runner label.
    pub fn set_hosted(&self, hosted: bool) {
        self.0.hosted.store(hosted, Ordering::SeqCst);
    }

    /// The runner label of this process when it picks its profile by that label: a hosted
    /// runner with a label, the feature on, and no pointer for `project`.
    fn hosted_label(&self, project: &str) -> Option<String> {
        if !self.0.hosted.load(Ordering::SeqCst) || !self.0.profiles.is_enabled() {
            return None;
        }
        let label = self.runner_label()?;
        (!self.0.profiles.has_pointer(project)).then_some(label)
    }

    /// The label of a hosted runner with no pointer, the verified commit of `project`, and the
    /// slug and name of every profile there whose `[runner]` labels hold the label, by slug.
    /// `None` when the label does not pick the profile or the verified commit is not read.
    fn runner_candidates(&self, project: &str) -> Option<(String, String, Vec<(String, String)>)> {
        let label = self.hosted_label(project)?;
        let commit = self.repos().verified_commit(project)?;
        let At::Read(at) = self.0.commits.at(project, &commit) else {
            return None;
        };
        let mut found: Vec<(String, String)> = at
            .profiles
            .iter()
            .filter(|(_, profile)| profile.runner.labels.iter().any(|known| known == &label))
            .map(|(slug, profile)| (slug.clone(), profile.name.clone()))
            .collect();
        found.sort();
        Some((label, commit, found))
    }

    /// The profile a hosted runner with no pointer takes: the one profile at the verified commit
    /// whose `[runner]` labels hold its label.
    fn runner_selected(&self, project: &str) -> Option<ActiveProfile> {
        let (_, commit, found) = self.runner_candidates(project)?;
        let [(slug, name)] = <[(String, String); 1]>::try_from(found).ok()?;
        Some(ActiveProfile { slug, name, commit })
    }

    /// Why a hosted runner with no pointer has no profile, once the verified commit is read: no
    /// profile, or several, list its label.
    pub(crate) fn runner_unselected(&self, project: &str) -> Option<String> {
        let (label, _, found) = self.runner_candidates(project)?;
        match found.len() {
            0 => Some(format!(
                "no profile lists runner label {label} in [runner] labels"
            )),
            1 => None,
            _ => {
                let slugs: Vec<&str> = found.iter().map(|(slug, _)| slug.as_str()).collect();
                Some(format!(
                    "several profiles list runner label {label} in [runner] labels: {}",
                    slugs.join(", ")
                ))
            }
        }
    }

    /// Whether a profile may be active for `project` here: a pointer names one, or this is a
    /// hosted runner with a label that picks one.
    pub fn selects(&self, project: &str) -> bool {
        self.0.profiles.has_pointer(project)
            || (self.0.hosted.load(Ordering::SeqCst)
                && self.0.profiles.is_enabled()
                && self.runner_label().is_some())
    }

    /// The profile check of the verify job: the dispatcher's preflight (the install actions,
    /// then the fast set), then the deep verify; a required requirement that fails fails it,
    /// and so does a hosted runner whose label picks no profile.
    pub fn runner_verify(&self, project: &str, cx: &mut App) -> Task<Result<String, String>> {
        let preflight = self.preflight(project, PreflightScope::Dispatcher, cx);
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            preflight.await.map_err(|problems| {
                let text: Vec<String> = problems
                    .iter()
                    .map(|problem| problem.message.clone())
                    .collect();
                format!("the profile's install and preflight: {}", text.join("; "))
            })?;
            let Some(active) = this.master_values(&project).map(|(active, _)| active) else {
                return Ok("no project profile is active here; nothing was checked".to_string());
            };
            let steps = this
                .runner_plan(&project)
                .steps
                .iter()
                .filter(|step| matches!(step, crate::preflight::RunnerStep::Install(_)))
                .count();
            let deep = cx.update(|cx| this.verify(&project, crate::verify::VerifyScope::Deep, cx));
            let report = deep.await;
            let failed: Vec<String> = report
                .results
                .iter()
                .filter(|result| !result.advisory)
                .filter_map(|result| match &result.status {
                    crate::verify::Status::Failed { .. } => Some(result.id.clone()),
                    _ => None,
                })
                .collect();
            if failed.is_empty() {
                Ok(format!(
                    "profile {}: {steps} install steps ran; verify --deep passed ({} requirements)",
                    active.slug,
                    report.results.len()
                ))
            } else {
                Err(format!(
                    "profile verify --deep failed: {}",
                    failed.join(", ")
                ))
            }
        })
    }

    /// The scripts a runner runs: the profile folder at the verified commit of main, written to a
    /// folder of its own. Nothing is run when master's folder is not read or cannot be written.
    pub fn main_scripts(&self, project: &str, slug: &str) -> Scripts {
        let Some((active, at)) = self.master_values(project) else {
            return Scripts::NotReviewed;
        };
        let Some(folder) = at.folders.get(slug) else {
            return Scripts::NotReviewed;
        };
        match self
            .profiles()
            .store()
            .runner_copy(project, slug, &active.commit, folder)
        {
            Ok(copy) => match copy.profile() {
                Some(_) => Scripts::Confirmed(Arc::new(copy)),
                None => Scripts::Untrusted("profile.toml at main does not parse".to_string()),
            },
            Err(error) => Scripts::Untrusted(format!(
                "the profile at main cannot be put in place for this runner ({error:#})"
            )),
        }
    }

    /// What this source asks of the machine.
    pub fn facts(&self) -> Arc<dyn MachineFacts> {
        self.0
            .facts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The home and host the tokens of every profile expand with.
    pub fn machine_tokens(&self) -> &MachineTokens {
        &self.0.machine
    }

    /// The profiles of `commit` of `project`, read once (off the main thread) and kept.
    pub fn load_commit(
        &self,
        project: &str,
        commit: &str,
        cx: &App,
    ) -> Task<Option<Arc<CommitProfiles>>> {
        self.0.commits.load(project, commit, cx)
    }

    pub fn scheduler(&self) -> Arc<dyn SchedulerRunner> {
        self.0
            .scheduler
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The edits to the environment of every run trigger `trigger` of `project` starts: what the
    /// install wrote to the environment file of scope `timer:<trigger>`, with each `secret`
    /// comment resolved now from the sources the active profile names (the environment, a file,
    /// or what the writer already holds of the keychain). Nothing is read from master's live
    /// variables, so a timer's variables never reach a lane job and an edit of the profile that
    /// was not installed changes nothing.
    pub fn timer_env(&self, project: &str, trigger: &str) -> Vec<EnvEdit> {
        let Some(active) = self.active(project) else {
            return Vec::new();
        };
        let store = self.0.profiles.store();
        let Ok(folder) = crate::install::env_dir(store, project, &active.slug) else {
            return Vec::new();
        };
        let stem = bongos_project_profile_model::plan::env_file_stem(&format!("timer:{trigger}"));
        let file = folder.join(format!(
            "{stem}.{}",
            bongos_project_profile_model::plan::ENV_EXTENSION
        ));
        let Ok(text) = std::fs::read_to_string(&file) else {
            return Vec::new();
        };
        let master = self.master_values(project);
        let profile = master
            .as_ref()
            .and_then(|(active, at)| Some((at.profiles.get(&active.slug)?, at)));
        let facts = self
            .0
            .facts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let resolve = |name: &str| -> Option<String> {
            let sources = match profile {
                Some((profile, at)) => {
                    let scope = ProfileAt {
                        profile,
                        slug: &active.slug,
                        kinds: at.kinds.as_ref(),
                    }
                    .scope(project, &self.0.machine, None);
                    secret_sources(profile, name, &scope)
                }
                None => vec![SecretSource::Env, SecretSource::Keychain],
            };
            sources.iter().find_map(|source| match source {
                SecretSource::Env => facts
                    .env_var(name)
                    .and_then(SecretValue::new)
                    .map(|value| value.to_env_value()),
                SecretSource::File(path) => crate::secrets::read_secret_file(Path::new(path))
                    .ok()
                    .and_then(SecretValue::new)
                    .map(|value| value.to_env_value()),
                SecretSource::Keychain => self.0.secrets.env_value(project, name),
                SecretSource::Unknown(_) => None,
            })
        };
        crate::timers::env_edits(&text, &resolve, &self.engine_only())
    }

    pub fn profiles(&self) -> &ProjectProfiles {
        &self.0.profiles
    }

    /// The reader of `project`'s secrets from the sources a profile names.
    pub fn secret_reader(&self, project: &str, cx: &App) -> SecretReader {
        let credentials = self
            .0
            .credentials
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| zed_credentials_provider::global(cx));
        SecretReader {
            project: project.to_string(),
            facts: self
                .0
                .facts
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            credentials,
            executor: cx.background_executor().clone(),
            deadline: CHECK_DEADLINE,
        }
    }

    /// The names of the secrets the writer keeps for `project`.
    pub fn cached_secret_names(&self, project: &str) -> Vec<String> {
        self.0.secrets.names(project)
    }

    /// Resolves every secret a live variable of master's active profile references into the
    /// writer's cache of `project`, replacing what it held. Does nothing unless this process
    /// keeps the project's rows (it is the writer); a resolution that a newer one or a drain
    /// overtook keeps nothing.
    pub fn resolve_secrets(&self, project: &str, cx: &mut App) {
        let Some(ticket) = self.0.secrets.begin(project) else {
            return;
        };
        let wanted: Vec<(String, Vec<_>)> = match self.master_values(project) {
            Some((active, at)) => match at.profiles.get(&active.slug) {
                Some(profile) => {
                    let scope = ProfileAt {
                        profile,
                        slug: &active.slug,
                        kinds: at.kinds.as_ref(),
                    }
                    .scope(project, &self.0.machine, None);
                    live_secret_names(profile)
                        .into_iter()
                        .map(|name| {
                            let sources = secret_sources(profile, &name, &scope);
                            (name, sources)
                        })
                        .collect()
                }
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        let reader = self.secret_reader(project, cx);
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            let mut values = BTreeMap::new();
            for (name, sources) in wanted {
                match reader.resolve(&name, &sources, cx).await {
                    Resolved::Found { value, .. } => {
                        values.insert(name, value);
                    }
                    Resolved::Missing { tried } => log::warn!(
                        "project profile: secret '{name}' of {project} does not resolve \
                         (looked in: {}); variables that use it are not set",
                        tried.join(", ")
                    ),
                }
            }
            this.0.secrets.store(&project, ticket, values);
        })
        .detach();
    }

    /// Reads master's verified commit of `project` (and follows its new ones) when it is not
    /// read yet; resolves once it is read or failed.
    pub fn read_master(&self, project: &str, cx: &mut App) -> Task<()> {
        self.watch(project, cx);
        let commits = self.repos().verified_commit(project).into_iter().collect();
        self.read_all(project, commits, cx)
    }

    /// Whether master's verified commit is read.
    pub fn master_is_read(&self, project: &str) -> bool {
        self.repos()
            .verified_commit(project)
            .is_some_and(|commit| matches!(self.0.commits.at(project, &commit), At::Read(_)))
    }

    /// The active profile at master and every lane location as it applies now: a lane's
    /// applied row when the writer keeps one, else master's locations for it.
    pub fn verify_inputs(&self, project: &str) -> Option<VerifyInputs> {
        let (active, commit, at) = self.master_at(project)?;
        let profile = at.profiles.get(&active.slug)?.clone();
        let profile_at = ProfileAt {
            profile: &profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        };
        let master = Master {
            project,
            commit: &commit,
            at: profile_at,
            machine: &self.0.machine,
        };
        let stored = self.applied_rows().get(project).cloned().flatten();
        let mut lanes = master.lanes();
        if let Some(rows) = &stored {
            lanes.extend(rows.lanes.keys().cloned());
        }
        let applied = Applied {
            lanes: lanes
                .into_iter()
                .map(|lane| {
                    let row = stored
                        .as_ref()
                        .and_then(|rows| rows.lanes.get(&lane).cloned())
                        .unwrap_or_else(|| master.lane(&lane));
                    (lane, row.locations)
                })
                .collect(),
        };
        let scope = profile_at.scope(project, &self.0.machine, None);
        Some(VerifyInputs {
            slug: active.slug.clone(),
            profile: profile.clone(),
            scope,
            applied,
        })
    }

    fn applied_rows(&self) -> std::sync::MutexGuard<'_, HashMap<String, Option<AppliedRows>>> {
        self.0
            .applied
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// The writer participant of this source: it keeps the applied rows from `started` to
    /// `drain`.
    pub fn participant(&self) -> Rc<dyn WriterParticipant> {
        Rc::new(Participant {
            source: self.clone(),
            follows: Rc::default(),
            drains: Rc::default(),
        })
    }

    pub fn repos(&self) -> &Arc<dyn ProfileRepos> {
        self.0.commits.repos()
    }

    /// Makes this the project profile of 48's lanes and 51's pools and the source of the
    /// settings overrides, and follows the repository of every
    /// project this process becomes the writer of.
    pub fn register(&self, cx: &mut App) {
        LaneProfiles::register(Arc::new(self.clone()), cx);
        WriterParticipants::register(self.participant(), cx);
        crate::pool_source::register(self, cx);
        crate::preflight::register_trigger(self, cx);
    }

    /// The active profile, when the feature is on and the pointer names a profile master has;
    /// with no pointer on a hosted runner, the one profile whose `[runner]` labels hold its label.
    fn active(&self, project: &str) -> Option<ActiveProfile> {
        self.0
            .profiles
            .active(project)
            .or_else(|| self.runner_selected(project))
    }

    /// The commit the job of `lane` is pinned to, else master's; `None` when the lanes' state
    /// cannot be read.
    fn job_commit(&self, project: &str, lane: &LaneId, active: &ActiveProfile) -> Option<String> {
        match self.repos().job_commit(project, lane) {
            Ok(Some(commit)) => Some(commit),
            Ok(None) => Some(active.commit.clone()),
            Err(error) => {
                log::warn!(
                    "project profile: the job of {lane} in {project} cannot be read ({error:#}); \
                     it gets no profile values"
                );
                None
            }
        }
    }

    /// The profiles of the commit `lane`'s job values are read at, when it is read.
    fn job_values(
        &self,
        project: &str,
        lane: &LaneId,
    ) -> Option<(ActiveProfile, Arc<CommitProfiles>)> {
        let active = self.active(project)?;
        let commit = self.job_commit(project, lane, &active)?;
        match self.0.commits.at(project, &commit) {
            At::Read(at) => Some((active, at)),
            At::Reading | At::Unknown | At::Failed => {
                log::warn!(
                    "project profile: commit {commit} of {project} is not read; {lane} gets no \
                     profile values"
                );
                None
            }
        }
    }

    /// The profiles of master's verified commit the active profile was read at; while that
    /// commit is not read, the one master was last answered from.
    pub fn master_values(&self, project: &str) -> Option<(ActiveProfile, Arc<CommitProfiles>)> {
        self.master_at(project).map(|(active, _, at)| (active, at))
    }

    /// [`Self::master_values`] with the commit the profiles were read at.
    fn master_at(&self, project: &str) -> Option<(ActiveProfile, String, Arc<CommitProfiles>)> {
        let active = self.active(project)?;
        match self.0.commits.at(project, &active.commit) {
            At::Read(at) => {
                let commit = active.commit.clone();
                Some((active, commit, at))
            }
            _ => {
                let (commit, at) = self.0.commits.last_master(project)?;
                Some((active, commit, at))
            }
        }
    }

    /// Calls `f` with master's stop-first values of `project`; `None` with no active profile.
    fn with_master<T>(&self, project: &str, f: impl FnOnce(Option<&Master>) -> T) -> Option<T> {
        let (active, commit, at) = self.master_at(project)?;
        let master = at.profiles.get(&active.slug).map(|profile| Master {
            project,
            commit: &commit,
            at: ProfileAt {
                profile,
                slug: &active.slug,
                kinds: at.kinds.as_ref(),
            },
            machine: &self.0.machine,
        });
        Some(f(master.as_ref()))
    }

    /// Starts keeping the applied rows of `project`, which this process is the writer of.
    fn follow(&self, project: &str) {
        self.applied_rows().entry(project.to_string()).or_default();
        self.0.secrets.open(project);
    }

    /// Drops the applied rows and the secrets of `project` from memory (the secrets are
    /// zeroed): this process no longer writes them.
    fn unfollow(&self, project: &str) {
        self.applied_rows().remove(project);
        self.0.secrets.close(project);
    }

    /// Rewrites the applied rows of `project` from master in one writer transaction (see
    /// [`applied::rewrite`]) and keeps what it leaves. Does nothing unless this process keeps
    /// the project's rows. While master is not read (no profile is active yet) the stored rows
    /// are read as they are and nothing is written, so a restarted writer answers a running
    /// lane's stored locations from the start. A failed transaction changes no row: the rows
    /// kept before (else the stored ones) keep answering until the next change rewrites them.
    pub fn apply(&self, project: &str) {
        if !self.applied_rows().contains_key(project) {
            return;
        }
        let Some(writer) = self.repos().writer(project) else {
            return;
        };
        let repos = self.repos().clone();
        let host_live = |host: &str| repos.host_live(project, host);
        let result = self
            .with_master(project, |master| {
                writer.transact(|tx| applied::rewrite(tx, master, &host_live))
            })
            .unwrap_or_else(|| writer.read(applied::read_rows));
        let rows = match result {
            Ok(rows) => rows,
            Err(error) => {
                log::warn!(
                    "project profile: the applied locations of {project} were not rewritten \
                     ({error:#}); the next lane or commit change tries again"
                );
                let kept = matches!(self.applied_rows().get(project), Some(Some(_)));
                if kept {
                    return;
                }
                match writer.read(applied::read_rows) {
                    Ok(rows) => rows,
                    Err(error) => {
                        log::warn!(
                            "project profile: the applied locations of {project} cannot be \
                             read ({error:#})"
                        );
                        return;
                    }
                }
            }
        };
        if let Some(kept) = self.applied_rows().get_mut(project) {
            *kept = Some(rows);
        }
    }

    /// Whether the applied rows of `project` answer: with a profile active, or with a pointer
    /// while no master has been read in this process yet (or its read failed), when only the
    /// stored rows say where a running lane's trees are. Once any master was read with no
    /// active profile, nothing answers, even while a later master is read or fails: the stored
    /// rows may predate it.
    fn rows_answer(&self, project: &str) -> bool {
        if self.active(project).is_some() {
            return true;
        }
        if !self.0.profiles.has_pointer(project) {
            return false;
        }
        if self.0.commits.last_master(project).is_some() {
            return false;
        }
        match self.repos().verified_commit(project) {
            Some(commit) => !matches!(self.0.commits.at(project, &commit), At::Read(_)),
            None => true,
        }
    }

    /// The applied row of `lane`; `None` when no profile applies (see [`Self::rows_answer`]).
    pub fn applied_lane(&self, project: &str, lane: &LaneId) -> Option<AppliedLane> {
        if !self.rows_answer(project) {
            return None;
        }
        self.applied_rows()
            .get(project)?
            .as_ref()?
            .lanes
            .get(lane)
            .cloned()
    }

    /// The project-wide applied row; `None` when no profile applies.
    pub fn applied_project(&self, project: &str) -> Option<AppliedProject> {
        if !self.rows_answer(project) {
            return None;
        }
        self.applied_rows().get(project)?.as_ref()?.project.clone()
    }

    /// The "waiting for stop: target moves to P" lines of `lane`: one for each location whose
    /// applied path differs from master's. Empty with no active profile.
    pub fn waiting_for_stop(&self, project: &str, lane: &LaneId) -> Vec<String> {
        let applied = self.applied_lane(project, lane);
        self.with_master(project, |master| {
            master.map_or_else(Vec::new, |master| {
                applied::lane_lines(applied.as_ref(), &master.lane(lane))
            })
        })
        .unwrap_or_default()
    }

    /// The "waiting for stop" lines of the project-wide values (drive mounts, the repository
    /// location, the active profile), which move once no lane runs.
    pub fn project_waiting_for_stop(&self, project: &str) -> Vec<String> {
        let applied = self.applied_project(project);
        self.with_master(project, |master| {
            master.map_or_else(Vec::new, |master| {
                applied::project_lines(applied.as_ref(), &master.project())
            })
        })
        .unwrap_or_default()
    }

    /// Every "waiting for stop" line of `project`: the project-wide ones, then each lane's with
    /// the lane named first. Empty with no active profile.
    pub fn all_waiting_for_stop(&self, project: &str) -> Vec<String> {
        let mut lines = self.project_waiting_for_stop(project);
        let mut lanes: BTreeSet<LaneId> = self
            .with_master(project, |master| {
                master.map(Master::lanes).unwrap_or_default()
            })
            .unwrap_or_default();
        if let Some(Some(rows)) = self.applied_rows().get(project) {
            lanes.extend(rows.lanes.keys().cloned());
        }
        for lane in lanes {
            for line in self.waiting_for_stop(project, &lane) {
                lines.push(format!("{lane}: {line}"));
            }
        }
        lines
    }

    /// The commit counts are read at and its profiles: the dispatcher's adopted lane-table
    /// commit, else master's. While that commit is still being read, the one counts were last
    /// read at; after its read failed, none.
    fn count_values(&self, project: &str) -> Option<(ActiveProfile, Arc<CommitProfiles>)> {
        let active = self.active(project)?;
        let commit = self
            .repos()
            .table_commit(project)
            .unwrap_or_else(|| active.commit.clone());
        let at = match self.0.commits.at(project, &commit) {
            At::Read(at) => {
                self.0.commits.note_counts(project, &commit);
                at
            }
            At::Reading | At::Unknown => self.0.commits.last_counts(project)?.1,
            At::Failed => return None,
        };
        Some((active, at))
    }

    /// Every count the profile answers for `project` now, by kind.
    pub fn counts(&self, project: &str) -> BTreeMap<String, u32> {
        let Some((active, at)) = self.count_values(project) else {
            return BTreeMap::new();
        };
        let Some(profile) = at.profiles.get(&active.slug) else {
            return BTreeMap::new();
        };
        let values = ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        };
        profile
            .lanes
            .keys()
            .filter_map(|kind| Some((kind.clone(), values.count(kind)?)))
            .collect()
    }

    /// Reads `commit` of `project` (when not read yet) and, when the counts the profile answers
    /// changed with it, tells the dispatchers.
    async fn refresh(&self, project: &str, commit: &str, cx: &mut AsyncApp) {
        let before = self.counts(project);
        let load = cx.update(|cx| self.0.commits.load(project, commit, cx));
        load.await;
        self.apply(project);
        cx.update(|cx| self.resolve_secrets(project, cx));
        if self.counts(project) != before {
            cx.update(|cx| LaneProfiles::changed(cx));
        }
    }

    /// Reads master now and every new verified commit of `project` from now on, once for each
    /// project. Only a project that may have a profile here ([`Self::selects`]) is read.
    pub fn watch(&self, project: &str, cx: &mut App) {
        if !self.selects(project) {
            return;
        }
        let first = self
            .0
            .watched
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(project.to_string());
        if !first {
            return;
        }
        let Some(mut events) = self.repos().repo_events(project) else {
            self.forget(project);
            return;
        };
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            if let Some(commit) = this.repos().verified_commit(&project) {
                this.refresh(&project, &commit, cx).await;
            }
            while let Some(event) = events.next().await {
                let RepoEvent::VerifiedCommitChanged { commit } = event else {
                    continue;
                };
                if this.selects(&project) {
                    this.refresh(&project, &commit, cx).await;
                }
            }
            this.forget(&project);
        })
        .detach();
    }

    fn forget(&self, project: &str) {
        self.0
            .watched
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(project);
    }

    /// Reads each of `commits` of `project` not read yet; resolves once all are read or failed.
    fn read_all(&self, project: &str, commits: Vec<String>, cx: &mut App) -> Task<()> {
        let reads: Vec<_> = commits
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|commit| self.0.commits.load(project, &commit, cx))
            .collect();
        cx.background_spawn(async move {
            for read in reads {
                read.await;
            }
        })
    }
}

impl LaneProfileSource for ProfileLaneSource {
    fn name(&self, project: &str) -> Option<String> {
        self.active(project).map(|active| active.name)
    }

    fn count(&self, project: &str, kind: &str) -> Option<u32> {
        let (active, at) = self.count_values(project)?;
        let profile = at.profiles.get(&active.slug)?;
        ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .count(kind)
    }

    /// The path of `name` (`<dir>`, `<dir>-base`, `tree:<repo>`, `tree:<repo>:base`) in the
    /// lane's applied row, never master's: a running lane keeps its locations until it stops.
    /// A name the row lacks, or a lane with no row, uses 48's location.
    fn location(&self, project: &str, lane: &LaneId, name: &str) -> Option<PathBuf> {
        self.applied_lane(project, lane)?
            .locations
            .get(name)
            .map(PathBuf::from)
    }

    /// The profile's worktree root for `repo`: the location `worktrees.<repo>`, else `worktrees`,
    /// with every token but `{repo}` and `{slug}` expanded. Read from master at each call: a new
    /// root applies to trees created afterwards.
    fn worktree_root(&self, project: &str, repo: &str) -> Option<String> {
        let (active, at) = self.master_values(project)?;
        let profile = at.profiles.get(&active.slug)?;
        let named = &profile.locations.named;
        let root = named
            .get(&format!("worktrees.{repo}"))
            .or_else(|| named.get("worktrees"))?;
        let scope = ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .scope(project, &self.0.machine, None);
        match expand(&root.path, &scope) {
            Ok(template) => Some(template),
            Err(error) => {
                log::warn!(
                    "project profile: the worktree root of {repo} in {project} is ignored: {error}"
                );
                None
            }
        }
    }

    fn env(&self, project: &str, lane: &LaneId) -> Vec<EnvEdit> {
        let Some((active, at)) = self.job_values(project, lane) else {
            return Vec::new();
        };
        let Some(profile) = at.profiles.get(&active.slug) else {
            return Vec::new();
        };
        // A secret-backed variable is set only from the writer's cache.
        ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .env_guarded(
            project,
            lane,
            &self.0.machine,
            &|secret| self.0.secrets.env_value(project, secret),
            &self.engine_only(),
        )
    }

    fn project_env(&self, project: &str) -> Vec<EnvEdit> {
        let Some((active, at)) = self.master_values(project) else {
            return Vec::new();
        };
        let Some(profile) = at.profiles.get(&active.slug) else {
            return Vec::new();
        };
        ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .project_env(
            project,
            &self.0.machine,
            &|secret| self.0.secrets.env_value(project, secret),
            &self.engine_only(),
        )
    }

    fn floor(&self, project: &str, lane: &LaneId, location: &str) -> Option<u64> {
        let (active, at) = self.job_values(project, lane)?;
        let profile = at.profiles.get(&active.slug)?;
        ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .floor(lane, location)
    }

    /// Reads master and the lane-table commit the dispatcher record names first, so the
    /// dispatcher starts with the profile's counts, then checks the machine with the fast set
    /// (see [`crate::preflight`]). An ended run's commit is read too (counts still answer from
    /// master for it), so a dispatcher that adopts it finds it read. The counts are computed
    /// before the new dispatcher record is written.
    fn verify_dispatcher(&self, project: &str, cx: &mut App) -> Task<Result<(), Vec<Problem>>> {
        self.preflight(project, PreflightScope::Dispatcher, cx)
    }

    /// Reads the commit the lane's job is pinned to (master for a lane with no job) before the
    /// job is prepared, so its `env` and floors are that commit's, then checks the lane's part
    /// of the machine. When that commit or the lanes' state cannot be read the lane waits: a
    /// problem is returned, and the next verify reads again.
    fn verify_lane(
        &self,
        project: &str,
        lane: &LaneId,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        self.preflight(project, PreflightScope::Lane(lane.clone()), cx)
    }
}

impl ProfileLaneSource {
    /// What a preflight of `scope` waits for before it checks the machine; `None` when the
    /// preflight passes at once (no pointer and not a hosted runner with a label, or a lane
    /// with no commit to read). Only the dispatcher and lane scopes read commits, and only here:
    /// a process that is not the writer reads none until something verifies.
    pub fn before_preflight(
        &self,
        project: &str,
        scope: &PreflightScope,
        cx: &mut App,
    ) -> Option<Before> {
        if !self.selects(project) {
            return None;
        }
        match scope {
            PreflightScope::Run | PreflightScope::Trigger(_) => {
                let read = self.read_master(project, cx);
                Some(Before {
                    read: cx.background_spawn(async move {
                        read.await;
                        Ok(())
                    }),
                    pinned: None,
                })
            }
            PreflightScope::Dispatcher => {
                self.watch(project, cx);
                let commits = [
                    self.repos().verified_commit(project),
                    self.repos().recorded_table_commit(project),
                ]
                .into_iter()
                .flatten()
                .collect();
                let read = self.read_all(project, commits, cx);
                Some(Before {
                    read: cx.background_spawn(async move {
                        read.await;
                        Ok(())
                    }),
                    pinned: None,
                })
            }
            PreflightScope::Lane(lane) => {
                self.watch(project, cx);
                let commit = match self.repos().job_commit(project, lane) {
                    Ok(Some(commit)) => commit,
                    Ok(None) => self.repos().verified_commit(project)?,
                    Err(error) => {
                        return Some(Before {
                            read: Task::ready(Err(vec![unreadable(format!(
                                "the job of {lane} cannot be read: {error:#}"
                            ))])),
                            pinned: None,
                        });
                    }
                };
                self.0.commits.note_lane(project, lane, &commit);
                let read = self.0.commits.load(project, &commit, cx);
                let pinned = commit.clone();
                Some(Before {
                    read: cx.background_spawn(async move {
                        match read.await {
                            Some(_) => Ok(()),
                            None => Err(vec![unreadable(format!(
                                "the profile at commit {commit} cannot be read"
                            ))]),
                        }
                    }),
                    pinned: Some(pinned),
                })
            }
        }
    }

    /// The required secrets the variables `lane` gets at `commit` reference that the writer's
    /// cache holds no value for. The cache resolves only the secrets of master's live
    /// variables, never those of a pinned commit, so a secret only an older pinned commit
    /// references is missing here and the lane waits rather than run with the variable unset.
    /// Empty in a process that does not keep the project's cache (not the writer), which sets
    /// no secret-backed variable either; a variable bound to an engine-only secret is a problem
    /// in every process.
    pub fn lane_secret_problems(
        &self,
        project: &str,
        lane: &LaneId,
        commit: &str,
        slug: &str,
    ) -> Vec<Problem> {
        let At::Read(at) = self.0.commits.at(project, commit) else {
            return Vec::new();
        };
        let Some(profile) = at.profiles.get(slug) else {
            return Vec::new();
        };
        let mut problems = self.engine_only_problems(profile, lane);
        if !self.0.secrets.is_open(project) {
            return problems;
        }
        let kept = self.0.secrets.names(project);
        let wanted: BTreeSet<&str> = profile
            .variable
            .iter()
            .filter(|variable| scope_covers(&variable.scope, lane))
            .filter_map(|variable| variable.secret.as_deref())
            .filter(|name| {
                profile
                    .secrets
                    .get(*name)
                    .is_some_and(|secret| secret.required == Some(true))
            })
            .collect();
        problems.extend(
            wanted
                .into_iter()
                .filter(|name| !kept.iter().any(|kept| kept == name))
                .map(|name| Problem {
                    requirement: format!("secret:{name}"),
                    message: format!("secret '{name}' does not resolve for {lane}"),
                    hint: Some(
                        "make it available from a source the profile names; the lane's next \
                         check passes once it resolves"
                            .to_string(),
                    ),
                }),
        );
        problems
    }

    /// One problem for each variable `lane` gets that the profile binds to an engine-only
    /// secret: a lane with such a variable fails its nodes, so it waits until the profile is
    /// changed.
    fn engine_only_problems(&self, profile: &Profile, lane: &LaneId) -> Vec<Problem> {
        let engine_only = self.engine_only();
        profile
            .variable
            .iter()
            .filter(|variable| scope_covers(&variable.scope, lane))
            .filter_map(|variable| {
                let secret = variable.secret.as_deref()?;
                engine_only.contains(secret).then(|| Problem {
                    requirement: format!("variable:{}", variable.name),
                    message: format!(
                        "variable '{}' is bound to the engine-only secret '{secret}'",
                        variable.name
                    ),
                    hint: Some(
                        "an engine-only secret reaches no node; bind the variable to a code \
                         repository's token or remove it"
                            .to_string(),
                    ),
                })
            })
            .collect()
    }
}

/// What a preflight waits for before it checks the machine.
pub struct Before {
    /// Resolves once the commits are read, or to the problems that stop the preflight.
    pub read: Task<Result<(), Vec<Problem>>>,
    /// The commit a lane's job is pinned to.
    pub pinned: Option<String>,
}

/// The problem that keeps a lane waiting while its profile values cannot be read.
pub fn unreadable(message: String) -> Problem {
    Problem {
        requirement: "project profile".to_string(),
        message,
        hint: Some(
            "the lane waits and its next check reads the profile again; see the log for the \
             cause"
                .to_string(),
        ),
    }
}

/// What the profile keeps in the process that is a project's writer, set up on `started` and
/// dropped on `drain`: the repository followed for new verified commits, and the applied rows
/// with the subscription that rewrites them on every lane-state change, and the secrets live
/// variables use, resolved into memory only.
struct Participant {
    source: ProfileLaneSource,
    /// The subscription to each project's state writer, by project.
    follows: Rc<RefCell<HashMap<String, Task<()>>>>,
    /// How many times each project was drained: a `begin` deferred before a drain finds the
    /// count moved and does nothing.
    drains: Rc<RefCell<HashMap<String, u64>>>,
}

impl Participant {
    fn drains_of(drains: &Rc<RefCell<HashMap<String, u64>>>, project: &str) -> u64 {
        drains.borrow().get(project).copied().unwrap_or(0)
    }

    fn begin(
        source: &ProfileLaneSource,
        follows: &Rc<RefCell<HashMap<String, Task<()>>>>,
        project: &str,
        cx: &mut App,
    ) {
        source.watch(project, cx);
        source.follow(project);
        if !follows.borrow().contains_key(project) {
            let task = Self::rewrite_on_change(source, project, cx);
            follows.borrow_mut().insert(project.to_string(), task);
        }
        // Reads the rows kept in run state (a restart keeps a running lane's tree) and rewrites
        // those that may move now, then resolves the secrets live variables use.
        source.apply(project);
        source.resolve_secrets(project, cx);
    }

    /// Rewrites the applied rows on every change of the lanes' state. With no state writer
    /// yet, waits for one at each new verified commit, then reads the rows and follows it.
    fn rewrite_on_change(source: &ProfileLaneSource, project: &str, cx: &mut App) -> Task<()> {
        let this = source.clone();
        let followed = project.to_string();
        let (writer, mut commits) = match source.repos().writer(project) {
            Some(writer) => (Some(writer), None),
            None => (None, source.repos().repo_events(project)),
        };
        let mut events = writer.as_ref().map(|writer| writer.subscribe());
        cx.spawn(async move |_| {
            if events.is_none() {
                let Some(commits) = commits.as_mut() else {
                    return;
                };
                while let Some(event) = commits.next().await {
                    if !matches!(event, RepoEvent::VerifiedCommitChanged { .. }) {
                        continue;
                    }
                    if let Some(writer) = this.repos().writer(&followed) {
                        events = Some(writer.subscribe());
                        this.apply(&followed);
                        break;
                    }
                }
            }
            let Some(mut events) = events else {
                return;
            };
            while let Some(event) = events.next().await {
                let StateEvent::Changed { namespaces, .. } = event;
                // The rows' own writes come back here too; only the lanes' state matters.
                if namespaces
                    .iter()
                    .any(|namespace| namespace == LANES_NAMESPACE)
                {
                    this.apply(&followed);
                }
            }
        })
    }
}

impl WriterParticipant for Participant {
    fn started(&self, project: &str, cx: &mut App) {
        let listed = OpenProjectRepos::listed(cx)
            .iter()
            .any(|loaded| loaded.repo().location().id == project);
        if listed {
            Self::begin(&self.source, &self.follows, project, cx);
        } else {
            // A window lists its repository as open a moment after it announces itself as the
            // writer: try again once this update ends, unless the project is drained by then.
            let source = self.source.clone();
            let follows = self.follows.clone();
            let drains = self.drains.clone();
            let drained = Self::drains_of(&drains, project);
            let project = project.to_string();
            cx.defer(move |cx| {
                if Self::drains_of(&drains, &project) == drained {
                    Self::begin(&source, &follows, &project, cx);
                }
            });
        }
    }

    /// Stops rewriting the applied rows and drops them and the secrets from memory (the secrets
    /// are zeroed); the rows stay in run state for the next writer. A `begin` still deferred
    /// from `started` is dropped. A secret resolution still running finishes, but its store
    /// is refused, so the values it read are zeroed and nothing is kept.
    fn drain(&self, project: &str, _cx: &mut App) -> Task<()> {
        *self
            .drains
            .borrow_mut()
            .entry(project.to_string())
            .or_default() += 1;
        self.follows.borrow_mut().remove(project);
        self.source.unfollow(project);
        Task::ready(())
    }

    /// `started` comes again after an undrain and sets everything up anew.
    fn undrain(&self, _project: &str, _cx: &mut App) -> anyhow::Result<()> {
        Ok(())
    }
}
