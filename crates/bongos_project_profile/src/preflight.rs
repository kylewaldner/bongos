//! The preflight: the checks of the active profile that run before a dispatcher, a lane job, a
//! triggered run or any other run starts.
//!
//! - One function, [`ProjectProfiles::preflight`], answers every [`PreflightScope`]. `Run`,
//!   `Dispatcher` and `Trigger` run the fast set (every requirement that is not `deep`); `Lane`
//!   runs the lane subset: the drives its locations are on, the `on-drive`, `exists`,
//!   `writable`, `free` and `length` requirements of its applied locations, the `separate`
//!   groups that hold one of them, and `tool` (presence only). No probe and no subprocess runs
//!   per lane job, so the budget holds.
//! - A participant labeled as one of the profile's runners ([`RunnerPlan`]) runs the profile's
//!   install actions before the checks of a `Run` or `Dispatcher` start only, once per
//!   (project, profile, install actions) in the process: a start that arrives while they run
//!   waits for them and shares how they ended, and only a success is remembered. A `Lane` or
//!   `Trigger` start never installs; it checks its requirements as any participant does.
//! - The requirements run concurrently and the whole preflight has
//!   `project_profile.preflight_budget_ms` (on the executor's clock); a requirement still
//!   running at the deadline fails "did not finish within the preflight budget" and is named.
//!   A probe past its own limit fails before that and is named by verify's check.
//! - A failed requirement that is not advisory refuses the start with the list of problems and
//!   no override; a failed advisory one only logs a warning. A profile location never falls back
//!   to the project's own: an unmounted drive or an unwritable root fails.
//! - Every refusal is written to the project's `kv("project-profile")` key `last-refusal` by the
//!   writer (scope, time, requirement ids and messages, never a secret) and announced as
//!   [`ProfileEvent::Refused`].
//! - With no active profile every seam passes at once, but for one case: a firing of a timer
//!   that an installed profile put in the scheduler is refused "project profile 'desk' is not
//!   active here" while that profile is no longer the active one or no longer on master.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_lanes::Problem;
use bongos_lanes_model::LaneId;
use bongos_pools::TriggerPreflight;
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::requirements::{Kind, Requirement, SecretSource, secret_sources};
use bongos_workflow_model::FailureReason;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{App, AsyncApp, Task};
use settings::Settings as _;

use crate::confirmation::{
    ConfirmedCopy, Ran, RunOptions, Scripts, run_confirmed, run_confirmed_with, untrusted_text,
};
use crate::exporter::KV_NAMESPACE;
use crate::lane_source::{ProfileLaneSource, VerifyInputs, global_source};
use crate::profile_settings::ProjectProfileSettings;
use crate::profiles::{ProfileEvent, ProjectProfiles};
use crate::secrets::Resolved;
use crate::verify::{
    Sink, Status, VerifyScope, results_of, run_into, select, trusted_requirements,
};

/// What a requirement that is still running at the deadline fails with, after its name.
pub const BUDGET_MISSED: &str = "did not finish within the preflight budget";

/// The `kv` key of the last refusal.
pub const LAST_REFUSAL_KEY: &str = "last-refusal";

/// What a triggered run's refusal says before its problems.
pub const TRIGGER_REFUSAL: &str = "project profile verify failed: ";

/// The budget when the settings are not registered: the default of
/// `project_profile.preflight_budget_ms`.
const DEFAULT_BUDGET: Duration = Duration::from_millis(2_000);

/// Where a start is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightScope {
    /// Any other workflow run of the project, and the per-run verify.
    Run,
    /// A dispatcher start.
    Dispatcher,
    /// A lane job, before its tree or directory is made.
    Lane(LaneId),
    /// A firing of the named trigger.
    Trigger(String),
}

impl PreflightScope {
    /// The scope as the record of the last refusal and the log say it.
    pub fn title(&self) -> String {
        match self {
            Self::Run => "run".to_string(),
            Self::Dispatcher => "dispatcher".to_string(),
            Self::Lane(lane) => format!("lane {lane}"),
            Self::Trigger(name) => format!("trigger {name}"),
        }
    }
}

/// One step a participant runs when it starts with nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunnerStep {
    /// The install action with this id.
    Install(String),
    /// The verify step.
    Verify,
}

/// What a participant runs for a profile: [`RunnerPlan::steps`] is every install action in the
/// profile's order, then verify, when the participant's label matches one of the profile's
/// `[runner]` labels; otherwise it is empty and the participant keeps today's behavior.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunnerPlan {
    /// Whether verify runs on this participant.
    pub runs_verify: bool,
    /// Whether the copy at the verified commit of main is the confirmed copy on this
    /// participant: no person reviews a profile on a runner, so its scripts are main's.
    pub main_is_confirmed: bool,
    /// The ordered steps: install actions, then verify.
    pub steps: Vec<RunnerStep>,
}

impl RunnerPlan {
    /// The plan of the participant labeled `label` (`None` when it has none). A profile with no
    /// `[runner]` table, or a label no runner label equals, gives the empty plan.
    pub fn for_participant(profile: &Profile, label: Option<&str>) -> Self {
        let matches = label.is_some_and(|label| profile.runner.labels.iter().any(|l| l == label));
        if !matches {
            return Self::default();
        }
        let mut steps: Vec<RunnerStep> = profile
            .install
            .iter()
            .map(|action| RunnerStep::Install(action.id.clone()))
            .collect();
        steps.push(RunnerStep::Verify);
        Self {
            runs_verify: true,
            main_is_confirmed: true,
            steps,
        }
    }
}

/// One install action a runner participant runs before its verify.
#[derive(Clone)]
pub struct RunnerInstall {
    pub project: String,
    /// The action, as the active profile declares it.
    pub action: bongos_project_profile_model::format::Install,
    /// The project's checkout, where a command runs unless it names its own folder.
    pub checkout: Option<PathBuf>,
    /// The confirmed copy of the profile, whose scripts alone may run; `None` when nothing was
    /// confirmed on this machine.
    pub copy: Option<Arc<ConfirmedCopy>>,
}

/// Runs the install actions of a runner participant ([`RunnerPlan`]) before its verify. A test
/// gives its own with [`ProfileLaneSource::set_installer`].
pub trait RunnerInstaller: Send + Sync + 'static {
    /// Runs `step`: `Err` carries why it failed.
    fn install(&self, step: RunnerInstall) -> BoxFuture<'static, Result<(), String>>;
}

/// The installer of the app: a `run_command` action runs its script from the confirmed copy
/// (as an install does) in its `cwd`, else in the project's checkout, else in the copy's
/// folder; its `skip_if` script, when it exits 0, skips it. The other actions (folders, links,
/// variables, timers, files) are left to `project profile: install` and only logged.
pub struct RealRunnerInstaller;

impl RunnerInstaller for RealRunnerInstaller {
    fn install(&self, step: RunnerInstall) -> BoxFuture<'static, Result<(), String>> {
        let id = step.action.id.clone();
        let Some(command) = step.action.run_command.clone() else {
            log::info!(
                "project profile: {}: install action {id} is not a command; a runner leaves it \
                 to project profile: install",
                step.project
            );
            return futures::future::ready(Ok(())).boxed();
        };
        let Some(copy) = step.copy else {
            return futures::future::ready(Err(
                "the profile's scripts were never confirmed on this machine: run project \
                 profile: install to review them"
                    .to_string(),
            ))
            .boxed();
        };
        let trusted = |script: &str| {
            copy.trusted(script)
                .map_err(|why| format!("script {script} {}", untrusted_text(&why)))
        };
        let program = match trusted(&command.script) {
            Ok(program) => program,
            Err(message) => return futures::future::ready(Err(message)).boxed(),
        };
        let skip_if = match command.skip_if.as_deref().map(trusted).transpose() {
            Ok(skip_if) => skip_if,
            Err(message) => return futures::future::ready(Err(message)).boxed(),
        };
        let cwd = match (&command.cwd, &step.checkout) {
            (Some(cwd), checkout) => {
                let cwd = match checkout {
                    Some(checkout) if Path::new(cwd).is_relative() => checkout.join(cwd),
                    _ => PathBuf::from(cwd),
                };
                if !cwd.is_dir() {
                    let message = format!("{} is not a directory", cwd.display());
                    return futures::future::ready(Err(message)).boxed();
                }
                cwd
            }
            (None, Some(checkout)) if checkout.is_dir() => checkout.clone(),
            (None, _) => copy.dir().to_path_buf(),
        };
        let timeout = command.timeout();
        let project = step.project;
        async move { run_install_command(&project, &id, command, program, skip_if, cwd, timeout).await }
        .boxed()
    }
}

/// Runs one install command: its `skip_if` first (satisfied when it exits 0), then `program`,
/// each stopped after `timeout`. `Err` carries why it failed (`Ok` when it fails on a step that
/// continues on failure).
pub(crate) async fn run_install_command(
    project: &str,
    id: &str,
    command: bongos_project_profile_model::format::RunCommand,
    program: PathBuf,
    skip_if: Option<PathBuf>,
    cwd: PathBuf,
    timeout: Duration,
) -> Result<(), String> {
    if let Some(check) = skip_if {
        let ran = run_confirmed(check, Vec::new(), cwd.clone(), timeout).await;
        if matches!(ran, Ran::Exited { success: true, .. }) {
            log::info!("project profile: {project}: install action {id} is satisfied");
            return Ok(());
        }
    }
    let started = std::time::Instant::now();
    let options = RunOptions {
        output_tail: INSTALL_FAILURE_TAIL_BYTES,
        ..RunOptions::default()
    };
    let ran = run_confirmed_with(program, command.args.clone(), cwd, timeout, options).await;
    let mut output_tail = Vec::new();
    let failure = match ran {
        Ran::Exited { success: true, .. } => {
            log::info!(
                "project profile: {project}: install action {id} ({}) finished in {:?}",
                command.script,
                started.elapsed()
            );
            return Ok(());
        }
        Ran::Exited {
            code,
            first_line,
            tail,
            ..
        } => {
            output_tail = tail;
            let code = code.map_or("a signal".to_string(), |code| format!("{code}"));
            match first_line {
                Some(line) => format!("{} exited with {code}: {line}", command.script),
                None => format!("{} exited with {code}", command.script),
            }
        }
        Ran::CouldNotStart(error) => format!("{} could not start: {error}", command.script),
        Ran::TimedOut { tail } => {
            output_tail = tail;
            let secs = timeout.as_secs();
            let limit = if secs.is_multiple_of(60) {
                format!("{} min", secs / 60)
            } else {
                format!("{secs} s")
            };
            format!(
                "install action {id} ({}) did not finish within {limit} and was stopped",
                command.script
            )
        }
    };
    let failure = with_output_tail(failure, &output_tail);
    if command.continue_on_failure {
        log::warn!(
            "project profile: {project}: install action {id}: {failure}; it continues on failure"
        );
        return Ok(());
    }
    Err(failure)
}

/// How many bytes of a failed install command's output the failure keeps.
const INSTALL_FAILURE_TAIL_BYTES: usize = 8 * 1024;
/// How many lines of that output the failure shows.
const INSTALL_FAILURE_TAIL_LINES: usize = 20;

/// `failure` followed by the last lines of the command's output, when it wrote any.
fn with_output_tail(failure: String, tail: &[u8]) -> String {
    let text = String::from_utf8_lossy(tail);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return failure;
    }
    let shown = &lines[lines.len().saturating_sub(INSTALL_FAILURE_TAIL_LINES)..];
    format!("{failure}\nlast output:\n{}", shown.join("\n"))
}

/// The requirement a failed install action of a runner is reported under: `install:<id>`.
pub fn install_requirement(id: &str) -> String {
    format!("install:{id}")
}

/// The install actions of `plan`, in its order, as `profile` declares them.
fn install_steps(
    plan: &RunnerPlan,
    profile: &Profile,
) -> Vec<bongos_project_profile_model::format::Install> {
    plan.steps
        .iter()
        .filter_map(|step| match step {
            RunnerStep::Install(id) => profile.install.iter().find(|action| &action.id == id),
            RunnerStep::Verify => None,
        })
        .cloned()
        .collect()
}

/// What a runner install is known by: the project, the profile's slug, and the
/// [`install_fingerprint`] of its actions.
pub type InstallKey = (String, String, u64);

/// How a runner install ended: `Err` is the problem that refuses the start.
pub type InstallOutcome = Result<(), Problem>;

/// A fingerprint of `actions` and, when one of them runs a command, of the confirmed scripts:
/// an edited install action (or a confirmed script) gives another, so it runs again.
fn install_fingerprint(
    actions: &[bongos_project_profile_model::format::Install],
    copy: Option<&ConfirmedCopy>,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    format!("{actions:?}").hash(&mut hasher);
    if actions.iter().any(|action| action.run_command.is_some()) {
        copy.map(|copy| &copy.confirmed().record.files)
            .hash(&mut hasher);
    }
    hasher.finish()
}

/// The runner installs of this process, by [`InstallKey`]: the ones that succeeded are not run
/// again, and a start that arrives while one runs waits for it and shares how it ended.
#[derive(Default)]
pub struct RunnerInstalls {
    done: BTreeSet<InstallKey>,
    running: BTreeMap<InstallKey, Vec<oneshot::Sender<InstallOutcome>>>,
}

/// What a start does about a runner install.
pub enum InstallTurn {
    /// It succeeded before: nothing runs.
    Done,
    /// Another start is running it: this one waits for how it ends.
    Wait(oneshot::Receiver<InstallOutcome>),
    /// This start runs it, and must [`RunnerInstalls::finish`] it.
    Run,
}

impl RunnerInstalls {
    fn begin(&mut self, key: &InstallKey) -> InstallTurn {
        if self.done.contains(key) {
            return InstallTurn::Done;
        }
        if let Some(waiting) = self.running.get_mut(key) {
            let (sender, receiver) = oneshot::channel();
            waiting.push(sender);
            return InstallTurn::Wait(receiver);
        }
        self.running.insert(key.clone(), Vec::new());
        InstallTurn::Run
    }

    /// Ends the install of `key`: it is marked done only when it succeeded, and every start
    /// waiting for it is told.
    fn finish(&mut self, key: &InstallKey, outcome: &InstallOutcome) {
        if outcome.is_ok() {
            self.done.insert(key.clone());
        }
        for waiter in self.running.remove(key).unwrap_or_default() {
            waiter.send(outcome.clone()).ok();
        }
    }
}

/// The install a start runs; dropped before it finished (the start was stopped), it ends the
/// install as failed so that the starts waiting for it go on.
struct RunningInstall {
    source: ProfileLaneSource,
    key: Option<InstallKey>,
    /// The action running now.
    current: String,
}

impl RunningInstall {
    fn finish(mut self, outcome: &InstallOutcome) {
        if let Some(key) = self.key.take() {
            self.source.runner_installs().finish(&key, outcome);
        }
    }
}

impl Drop for RunningInstall {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let outcome = Err(install_problem(
                &self.current,
                "the start that ran it was stopped",
            ));
            self.source.runner_installs().finish(&key, &outcome);
        }
    }
}

/// The problem a failed install action `id` refuses the start with.
fn install_problem(id: &str, message: &str) -> Problem {
    Problem {
        requirement: install_requirement(id),
        message: format!("install action {id} failed: {message}"),
        hint: Some(
            "fix the action and start again: verify runs once every install action of this \
             runner succeeded"
                .to_string(),
        ),
    }
}

impl ProjectProfiles {
    /// Checks the machine against the active profile of `project` before a start of `scope`.
    /// Resolves to `Ok` with no active profile, and to the problems that refuse the start
    /// otherwise.
    pub fn preflight(
        &self,
        project: &str,
        scope: PreflightScope,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        match global_source(cx) {
            Some(source) => source.preflight(project, scope, cx),
            None => Task::ready(Ok(())),
        }
    }
}

impl ProfileLaneSource {
    /// [`ProjectProfiles::preflight`] on this source.
    pub fn preflight(
        &self,
        project: &str,
        scope: PreflightScope,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        let Some(before) = self.before_preflight(project, &scope, cx) else {
            return Task::ready(Ok(()));
        };
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            let outcome = match before.read.await {
                Err(problems) => Err(problems),
                Ok(()) => {
                    this.machine_problems(&project, &scope, before.pinned, cx)
                        .await
                }
            };
            if let Err(problems) = &outcome {
                this.refuse(&project, &scope, problems);
            }
            outcome
        })
    }

    /// Runs the requirements `scope` selects within the budget.
    async fn machine_problems(
        &self,
        project: &str,
        scope: &PreflightScope,
        pinned: Option<String>,
        cx: &mut AsyncApp,
    ) -> Result<(), Vec<Problem>> {
        let installs_here = matches!(scope, PreflightScope::Run | PreflightScope::Dispatcher);
        let prepared = cx.update(|cx| {
            let Some(inputs) = self.verify_inputs(project) else {
                // The project has a pointer but master is not read (no verified commit, or its
                // read failed): nothing can be checked, so the start is refused rather than
                // let through. A read master that lacks the profile runs as if none is active.
                if !self.master_is_read(project) {
                    return Some(Err(crate::lane_source::unreadable(format!(
                        "the project profile of {project} is not read yet"
                    ))));
                }
                // A hosted runner with no pointer whose label picks no profile refuses a start
                // that would install: it has nothing to install or check.
                return installs_here
                    .then(|| self.runner_unselected(project))
                    .flatten()
                    .map(|why| {
                        Err(Problem {
                            requirement: NOT_ACTIVE_REQUIREMENT.to_string(),
                            message: why,
                            hint: Some(
                                "list the runner label in the [runner] labels of exactly one \
                                 profile"
                                    .to_string(),
                            ),
                        })
                    });
            };
            // A participant labeled as one of the profile's runners starts a run or a
            // dispatcher by installing (once per profile and set of install actions in this
            // process, until every action succeeded), then verifies; any other plans nothing and
            // keeps today's behavior. A lane job or a firing never installs: it checks its
            // requirements as any participant does.
            let plan = self.plan_for(&inputs.profile);
            // Under a runner label the copy at the verified commit of main is the confirmed
            // copy; any other participant runs only what a person confirmed.
            let scripts = if plan.main_is_confirmed {
                self.main_scripts(project, &inputs.slug)
            } else {
                Scripts::read(self.profiles().store(), project, &inputs.slug)
            };
            let wanted_secrets = if plan.main_is_confirmed {
                required_secrets(&inputs)
            } else {
                Vec::new()
            };
            let reader = (!wanted_secrets.is_empty()).then(|| self.secret_reader(project, cx));
            let actions = if installs_here {
                install_steps(&plan, &inputs.profile)
            } else {
                Vec::new()
            };
            let install = (!actions.is_empty()).then(|| {
                let copy = match &scripts {
                    Scripts::Confirmed(copy) => Some(copy.clone()),
                    _ => None,
                };
                let key = (
                    project.to_string(),
                    inputs.slug.clone(),
                    install_fingerprint(&actions, copy.as_deref()),
                );
                (key, actions, copy)
            });
            let all = trusted_requirements(&inputs, &scripts);
            // A declared directory at a protected location refuses every start, whatever the
            // scope: no job could write it.
            let protected = crate::protected_dirs::requirement_problems(
                &inputs.slug,
                &all,
                &bongos_project_repo::project_hooks(cx)
                    .map(|hooks| hooks.protected_locations.current())
                    .unwrap_or_default(),
            );
            let requirements = match scope {
                PreflightScope::Lane(lane) => lane_subset(all, lane),
                _ => select(all, &VerifyScope::Fast),
            };
            let mut secrets = match (scope, &pinned) {
                (PreflightScope::Lane(lane), Some(commit)) => {
                    self.lane_secret_problems(project, lane, commit, &inputs.slug)
                }
                _ => Vec::new(),
            };
            secrets.extend(protected);
            let budget = ProjectProfileSettings::try_get(cx)
                .map_or(DEFAULT_BUDGET, |settings| settings.preflight_budget);
            let checker = self.checker(project, scripts, cx);
            let install = install.map(|(key, actions, copy)| {
                let steps: Vec<RunnerInstall> = actions
                    .into_iter()
                    .map(|action| RunnerInstall {
                        project: project.to_string(),
                        action,
                        checkout: checker.repository.clone(),
                        copy: copy.clone(),
                    })
                    .collect();
                (key, steps)
            });
            Some(Ok((
                requirements,
                checker,
                budget,
                secrets,
                install,
                wanted_secrets,
                reader,
            )))
        });
        let (requirements, checker, budget, mut problems, install, wanted_secrets, reader) =
            match prepared {
                None => return Ok(()),
                Some(Err(problem)) => return Err(vec![problem]),
                Some(Ok(prepared)) => prepared,
            };

        // A required secret of a runner that is empty everywhere it is looked for refuses the
        // start: no install or verify runs without it.
        if let Some(reader) = reader {
            for (name, sources) in wanted_secrets {
                if let Resolved::Missing { tried } = reader.resolve(&name, &sources, cx).await {
                    problems.push(missing_secret_problem(&name, &tried));
                }
            }
            if !problems.is_empty() {
                return Err(problems);
            }
        }

        // The runner's install actions, in order and outside the verify budget; the first that
        // fails refuses the start, and verify does not run.
        if let Some((key, steps)) = install
            && let Err(problem) = self.install_once(project, key, steps).await
        {
            problems.push(problem);
            return Err(problems);
        }

        let sink = Sink::default();
        let timer = cx.background_executor().timer(budget);
        {
            let run = run_into(&requirements, &checker, cx, &sink);
            futures::pin_mut!(run);
            // Either every requirement answered, or the deadline passed and the rest is
            // dropped here; what answered is in the sink.
            futures::future::select(run, timer).await;
        }
        let results = results_of(&requirements, &sink, |requirement| Status::Failed {
            message: format!("{} {BUDGET_MISSED}", subject(requirement)),
            hint: Some("a drive or mount there may hang; check it and try again".to_string()),
        });
        for result in results {
            let Status::Failed { message, hint } = result.status else {
                continue;
            };
            if result.advisory {
                log::warn!("project profile: {project}: {}: {message}", result.id);
            } else {
                problems.push(Problem {
                    requirement: result.id,
                    message,
                    hint,
                });
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }

    /// Runs the install `steps` of `key` once: not again after they all succeeded, and not a
    /// second time alongside a start that is running them, whose outcome this one shares.
    async fn install_once(
        &self,
        project: &str,
        key: InstallKey,
        steps: Vec<RunnerInstall>,
    ) -> InstallOutcome {
        let turn = self.runner_installs().begin(&key);
        match turn {
            InstallTurn::Done => Ok(()),
            InstallTurn::Wait(outcome) => {
                log::info!(
                    "project profile: {project}: waits for the install of this runner that is \
                     running"
                );
                outcome.await.unwrap_or_else(|_| {
                    Err(install_problem("", "the start that ran it was stopped"))
                })
            }
            InstallTurn::Run => {
                log::info!(
                    "project profile: {project}: this runner installs {} action(s), then verifies",
                    steps.len()
                );
                let mut running = RunningInstall {
                    source: self.clone(),
                    key: Some(key),
                    current: String::new(),
                };
                let installer = self.installer();
                for step in steps {
                    let id = step.action.id.clone();
                    running.current = id.clone();
                    if let Err(message) = installer.install(step).await {
                        log::warn!(
                            "project profile: {project}: install action {id} failed: {message}"
                        );
                        let outcome = Err(install_problem(&id, &message));
                        running.finish(&outcome);
                        return outcome;
                    }
                }
                running.finish(&Ok(()));
                Ok(())
            }
        }
    }

    /// Records a refusal: the writer stores it as `last-refusal`, and the followers of the
    /// profiles' events are told.
    fn refuse(&self, project: &str, scope: &PreflightScope, problems: &[Problem]) {
        log::warn!(
            "project profile: {} of {project} refused: {}",
            scope.title(),
            problems
                .iter()
                .map(|problem| problem.message.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        );
        if let Some(writer) = self.repos().writer(project) {
            let value = refusal_value(scope, &self.profiles().now().to_rfc3339(), problems);
            let stored = writer.transact(|tx| tx.kv(KV_NAMESPACE).put(LAST_REFUSAL_KEY, value));
            if let Err(error) = stored {
                log::warn!("project profile: the refusal of {project} was not stored: {error:#}");
            }
        }
        self.profiles().emit(ProfileEvent::Refused {
            project: project.to_string(),
            scope: scope.clone(),
            problems: problems.to_vec(),
        });
    }
}

/// The requirement a missing required secret of a runner is reported under: `secret:<name>`.
pub fn missing_secret_requirement(name: &str) -> String {
    format!("secret:{name}")
}

/// The problem of a required secret that resolves to nothing: its failure reason is
/// [`FailureReason::MissingSecret`], and the message names the secret and the sources looked in,
/// never a value.
fn missing_secret_problem(name: &str, tried: &[String]) -> Problem {
    Problem {
        requirement: missing_secret_requirement(name),
        message: format!(
            "{}: required secret '{name}' is empty or not set (looked in: {})",
            FailureReason::MissingSecret.label(),
            tried.join(", ")
        ),
        hint: Some(format!(
            "give the runner a value for '{name}' from a source the profile names"
        )),
    }
}

/// The `required` secrets the profile declares, with the sources each is read from.
fn required_secrets(inputs: &VerifyInputs) -> Vec<(String, Vec<SecretSource>)> {
    inputs
        .profile
        .secrets
        .iter()
        .filter(|(_, secret)| secret.required == Some(true))
        .map(|(name, _)| {
            (
                name.clone(),
                secret_sources(&inputs.profile, name, &inputs.scope),
            )
        })
        .collect()
}

/// What a requirement is called in a message about it.
fn subject(requirement: &Requirement) -> String {
    match &requirement.kind {
        Kind::Probe { script, .. } => format!("probe {script}"),
        _ => requirement.id.clone(),
    }
}

/// The value of `last-refusal`: the scope, the time, and the ids and messages of the problems,
/// which hold no secret.
fn refusal_value(scope: &PreflightScope, at: &str, problems: &[Problem]) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("scope".to_string(), scope.title().into());
    table.insert("at".to_string(), at.to_string().into());
    table.insert(
        "requirements".to_string(),
        toml::Value::Array(
            problems
                .iter()
                .map(|problem| problem.requirement.clone().into())
                .collect(),
        ),
    );
    table.insert(
        "messages".to_string(),
        toml::Value::Array(
            problems
                .iter()
                .map(|problem| problem.message.clone().into())
                .collect(),
        ),
    );
    toml::Value::Table(table)
}

/// The requirements of a lane job: see the module's description. A `separate` group is kept
/// when one of its places is, or is inside or around, a place the lane uses.
fn lane_subset(all: Vec<Requirement>, lane: &LaneId) -> Vec<Requirement> {
    let mut out: Vec<Requirement> = select(all.clone(), &VerifyScope::Lane(lane.clone()))
        .into_iter()
        .filter(|requirement| {
            matches!(
                requirement.kind,
                Kind::Drive { .. }
                    | Kind::DriveLabel { .. }
                    | Kind::OnDrive { .. }
                    | Kind::Exists { .. }
                    | Kind::Writable { .. }
                    | Kind::FreeDrive { .. }
                    | Kind::FreeLocation { .. }
                    | Kind::Length { .. }
                    | Kind::Unexpandable { .. }
            )
        })
        .collect();
    let used: Vec<String> = out
        .iter()
        .filter_map(|requirement| match &requirement.kind {
            Kind::OnDrive { path, .. }
            | Kind::Exists { path, .. }
            | Kind::Writable { path, .. }
            | Kind::Length { path, .. }
            | Kind::FreeLocation { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    for requirement in &all {
        let holds = match &requirement.kind {
            Kind::Separate { locations } => locations.iter().any(|(_, place)| {
                used.iter().any(|path| {
                    Path::new(path).starts_with(place) || Path::new(place).starts_with(path)
                })
            }),
            Kind::Tool { .. } => true,
            _ => false,
        };
        if holds {
            out.push(requirement.clone());
        }
    }
    out
}

/// The requirement a firing refused by [`not_active`] names.
pub const NOT_ACTIVE_REQUIREMENT: &str = "project profile";

/// "project profile 'desk' is not active here".
pub fn not_active_text(slug: &str) -> String {
    format!("project profile '{slug}' is not active here")
}

/// The slugs of the installed profiles of `project` that put a timer named `trigger` in the
/// scheduler; none while the feature is off.
pub fn installed_with_timer(
    profiles: &ProjectProfiles,
    project: &str,
    trigger: &str,
) -> Vec<String> {
    if !profiles.is_enabled() {
        return Vec::new();
    }
    profiles
        .store()
        .installed_in(project)
        .into_iter()
        .filter(|installed| {
            installed.manifest.as_ref().is_ok_and(|manifest| {
                manifest.entries.iter().any(|entry| {
                    entry
                        .timer
                        .as_ref()
                        .is_some_and(|timer| timer.timer == trigger)
                })
            })
        })
        .map(|installed| installed.slug)
        .collect()
}

/// Why a firing is refused before any check: the profiles in `installed` (see
/// [`installed_with_timer`]) put its timer in the scheduler, and none of them is the active one
/// here any more (the pointer names another or none, or master no longer has it): "project
/// profile 'desk' is not active here". `None` when one of them is active.
pub fn not_active(
    profiles: &ProjectProfiles,
    project: &str,
    installed: &[String],
) -> Option<Problem> {
    let first = installed.first()?;
    let active = profiles.active(project).map(|active| active.slug);
    if active.is_some_and(|active| installed.contains(&active)) {
        return None;
    }
    Some(Problem {
        requirement: NOT_ACTIVE_REQUIREMENT.to_string(),
        message: not_active_text(first),
        hint: Some(
            "install it again with project profile: install, or remove its timers with project \
             profile: uninstall"
                .to_string(),
        ),
    })
}

/// Registers the preflight with 51: a triggered run is refused with the problems' messages
/// after "project profile verify failed: ".
pub fn register_trigger(source: &ProfileLaneSource, cx: &mut App) {
    let source = source.clone();
    TriggerPreflight::register(trigger_check(source), cx);
}

/// The check 51 runs for a firing: the fast set, its problems' messages prefixed so that the
/// failed firing reads "project profile verify failed: drive 'fast' not mounted".
pub fn trigger_check(
    source: ProfileLaneSource,
) -> impl Fn(&str, &str, &mut App) -> Task<Result<(), Vec<Problem>>> + 'static {
    move |project, trigger, cx| {
        let scope = PreflightScope::Trigger(trigger.to_string());
        let installed = installed_with_timer(source.profiles(), project, trigger);
        if installed.is_empty() {
            let task = source.preflight(project, scope, cx);
            return cx.spawn(async move |_| task.await.map_err(prefixed));
        }
        // An installed profile put this timer in the scheduler: the firing goes on only while
        // that profile is the active one, which needs master read in this process first.
        let read = source
            .profiles()
            .has_pointer(project)
            .then(|| source.read_master(project, cx));
        let source = source.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            if let Some(read) = read {
                read.await;
            }
            if let Some(problem) = not_active(source.profiles(), &project, &installed) {
                let problems = vec![problem];
                source.refuse(&project, &scope, &problems);
                return Err(problems);
            }
            let task = cx.update(|cx| source.preflight(&project, scope, cx));
            task.await.map_err(prefixed)
        })
    }
}

/// The problems of a refused firing, each message after "project profile verify failed: ".
fn prefixed(problems: Vec<Problem>) -> Vec<Problem> {
    problems
        .into_iter()
        .map(|problem| Problem {
            message: format!("{TRIGGER_REFUSAL}{}", problem.message),
            ..problem
        })
        .collect()
}
