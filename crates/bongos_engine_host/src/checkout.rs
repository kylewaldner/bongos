//! `bongos --engine-host --checkout <path>`: the headless engine of the project in a checkout of
//! its repository, started from the checkout alone. The `[authority]` table of the checkout's
//! `main` decides where the project's shared state lives; no flag names an authority.
//!
//! Under a remote authority (any system but `local`) the engine needs no record of the project
//! on this machine: its [`Location`] is the checkout plus a cache directory under the state
//! directory ([`checkout_cache_dir`]), made on first use. Under the local authority the state
//! lives only on this machine, so the project must have a location record there; a checkout
//! without one is refused, as is one whose record names another repository.
//!
//! Before the engine takes any work it asks the authority system what this engine lacks
//! ([`check_readiness`]); anything missing ends the process with [`NOT_READY_EXIT_CODE`] and one
//! line per missing thing on standard error. So does a remote that cannot be reached at start
//! ([`RemoteProbe`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use bongos_engine_protocol::exit::ExitClass;
use bongos_project_repo::{
    AuthoritySystem, EngineEnvironment, Git, LOCATIONS_FILE, Location, PushFailure,
    RepositoryLocations,
};
use bongos_project_repo_model::authority::{AuthorityRecord, LOCAL};
use bongos_project_repo_model::layout::{
    DEFINITIONS_DIR, FILES_DIR, PROFILES_DIR, PROJECT_FILE, STATE_DIR, WORKING_COPIES_DIR,
};
use futures::FutureExt as _;
use futures::future::BoxFuture;

/// The exit code of an engine that cannot run its project as the checkout says it must: the
/// authority system lacks something, the remote cannot be reached, or a local project has no
/// location record. A later start may succeed once what is missing is provided.
pub const NOT_READY_EXIT_CODE: i32 = ExitClass::HostStart as i32;

/// The exit code of any other failure to start from a checkout (it cannot be read).
pub const FAILED_EXIT_CODE: i32 = ExitClass::Refused as i32;

pub use bongos_core::paths::{CHECKOUT_CACHES_DIR, checkout_cache_dir};

/// The record, inside a checkout's cache directory, of the one location its engine opens.
pub const CHECKOUT_RECORD_FILE: &str = LOCATIONS_FILE;

/// What a local-authority checkout without a location record is refused with.
pub const NEEDS_LOCATION_RECORD: &str = "needs a location record under local authority";

/// How the start from a checkout ends early: the exit code and the lines for standard error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutExit {
    pub code: i32,
    pub lines: Vec<String>,
}

impl CheckoutExit {
    fn failed(line: impl Into<String>) -> Self {
        Self {
            code: FAILED_EXIT_CODE,
            lines: vec![line.into()],
        }
    }

    fn not_ready(lines: Vec<String>) -> Self {
        Self {
            code: NOT_READY_EXIT_CODE,
            lines,
        }
    }
}

/// The line of one thing that keeps project `project_id` from running under `system`.
pub fn not_ready_line(project_id: &str, system: &str, what: &str) -> String {
    format!("cannot run project {project_id} under {system} authority: {what}")
}

/// Reads the project file on the `main` of a checkout.
pub trait CheckoutReader {
    /// The text of `definitions/project.toml` on `main` in the checkout at `checkout`.
    fn main_project_file(&self, checkout: &Path) -> BoxFuture<'static, Result<String>>;

    /// The profile folders on `main`: each folder's name and the text of its `profile.toml`. A
    /// `main` with no profiles gives none.
    fn main_profile_files(
        &self,
        _checkout: &Path,
    ) -> BoxFuture<'static, Result<Vec<(String, String)>>> {
        futures::future::ready(Ok(Vec::new())).boxed()
    }
}

/// Reads a checkout with git. Needs no executor, so it runs before the app does.
pub struct GitCheckoutReader {
    pub git: Git,
}

impl CheckoutReader for GitCheckoutReader {
    fn main_project_file(&self, checkout: &Path) -> BoxFuture<'static, Result<String>> {
        let git = self.git.clone();
        let checkout = checkout.to_path_buf();
        async move {
            let object = format!(
                "{}:{DEFINITIONS_DIR}/{PROJECT_FILE}",
                bongos_project_repo::MAIN_BRANCH
            );
            git.run(&checkout, &["show", &object])
                .await
                .with_context(|| format!("reading {object} in {}", checkout.display()))
        }
        .boxed()
    }

    fn main_profile_files(
        &self,
        checkout: &Path,
    ) -> BoxFuture<'static, Result<Vec<(String, String)>>> {
        let git = self.git.clone();
        let checkout = checkout.to_path_buf();
        async move {
            let main = bongos_project_repo::MAIN_BRANCH;
            let tree = format!("{main}:{DEFINITIONS_DIR}/{PROFILES_DIR}");
            // No profiles folder on main is no profile, not a failure.
            let Ok(listing) = git
                .run(&checkout, &["ls-tree", "-r", "--name-only", &tree])
                .await
            else {
                return Ok(Vec::new());
            };
            let mut found = Vec::new();
            for line in listing.lines() {
                let Some((folder, file)) = line.trim().split_once('/') else {
                    continue;
                };
                if file != PROFILE_TOML {
                    continue;
                }
                let object = format!("{tree}/{folder}/{PROFILE_TOML}");
                let text = git
                    .run(&checkout, &["show", &object])
                    .await
                    .with_context(|| format!("reading {object} in {}", checkout.display()))?;
                found.push((folder.to_string(), text));
            }
            Ok(found)
        }
        .boxed()
    }
}

/// The file of a profile folder.
const PROFILE_TOML: &str = "profile.toml";

/// The profile a runner engine runs under, selected by its label.
#[derive(Clone, Debug, PartialEq)]
pub struct RunnerProfile {
    /// The name of the profile's folder on `main`.
    pub name: String,
    /// The `[runner.settings]` table as the JSON text of the user settings layer.
    pub settings_json: String,
}

/// Selects the profile whose `[runner] labels` holds `label` among `profiles` (folder name and
/// text of each `profile.toml`). None or several matching end the start with
/// [`NOT_READY_EXIT_CODE`], naming the profiles; the selected profile that does not validate
/// (a section outside `RUNNER_SETTABLE`, a bad cache) ends it with [`FAILED_EXIT_CODE`]. A
/// profile that does not parse declares no label, so it never matches.
pub fn select_runner_profile(
    label: &str,
    profiles: &[(String, String)],
) -> Result<RunnerProfile, CheckoutExit> {
    let mut matching = Vec::new();
    for (name, text) in profiles {
        let file = format!("{DEFINITIONS_DIR}/{PROFILES_DIR}/{name}/{PROFILE_TOML}");
        if let Ok(profile) = bongos_project_profile_model::parse_profile(&file, text)
            && profile.runner.labels.iter().any(|known| known == label)
        {
            matching.push((name.as_str(), file, profile));
        }
    }
    let names = |matching: &[(&str, String, _)]| {
        matching
            .iter()
            .map(|(name, _, _)| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match matching.len() {
        0 => Err(CheckoutExit::not_ready(vec![format!(
            "no profile on main lists the runner label `{label}`; add it to the [runner] labels              of one profile"
        )])),
        1 => {
            let (name, file, profile) = matching.remove(0);
            let rules = bongos_project_profile_model::validate::Rules::with_defaults(
                bongos_project_repo::OVERRIDABLE_PROJECT_KEYS
                    .iter()
                    .map(|key| key.to_string())
                    .collect(),
            );
            let errors: Vec<String> =
                bongos_project_profile_model::validate(&file, &profile, &rules)
                    .iter()
                    .filter(|problem| !problem.warning)
                    .map(ToString::to_string)
                    .collect();
            if !errors.is_empty() {
                return Err(CheckoutExit {
                    code: FAILED_EXIT_CODE,
                    lines: errors,
                });
            }
            let settings_json = serde_json::to_string(&profile.runner.settings)
                .map_err(|error| CheckoutExit::failed(format!("{file}: {error}")))?;
            Ok(RunnerProfile {
                name: name.to_string(),
                settings_json,
            })
        }
        _ => Err(CheckoutExit::not_ready(vec![format!(
            "the runner label `{label}` is listed by several profiles on main: {}; keep it in one",
            names(&matching)
        )])),
    }
}

/// Reads the profiles of `main` in `checkout` through `reader` and selects the one `label`
/// names (see [`select_runner_profile`]).
pub async fn read_runner_profile(
    label: &str,
    checkout: &Path,
    reader: &dyn CheckoutReader,
) -> Result<RunnerProfile, CheckoutExit> {
    let profiles = reader
        .main_profile_files(checkout)
        .await
        .map_err(|error| CheckoutExit::failed(format!("{error:#}")))?;
    select_runner_profile(label, &profiles)
}

/// Whether a remote can be reached at start.
pub trait RemoteProbe {
    /// `Err` with the reason when `remote` of the checkout at `checkout` cannot be reached. A
    /// remote that answers but refuses this engine counts as reached: readiness names the
    /// missing credential.
    fn reach(&self, checkout: &Path, remote: &str) -> BoxFuture<'static, Result<(), String>>;
}

/// Lists the remote's `main` with git, giving up after `timeout`. Its timer is a thread of its
/// own, so it runs before the app does.
pub struct GitRemoteProbe {
    pub git: Git,
    pub timeout: Duration,
}

/// How long the probe of the remote may take at start.
pub const REMOTE_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

impl RemoteProbe for GitRemoteProbe {
    fn reach(&self, checkout: &Path, remote: &str) -> BoxFuture<'static, Result<(), String>> {
        let git = self.git.clone();
        let checkout = checkout.to_path_buf();
        let remote = remote.to_string();
        let (expired, timeout) = futures::channel::oneshot::channel::<()>();
        let limit = self.timeout;
        std::thread::spawn(move || {
            std::thread::sleep(limit);
            expired.send(()).ok();
        });
        async move {
            let main = format!("refs/heads/{}", bongos_project_repo::MAIN_BRANCH);
            let timeout = async move {
                timeout.await.ok();
            };
            match git
                .list_remote_refs(&checkout, &remote, &[&main], timeout)
                .await
            {
                Ok(_) | Err(PushFailure::Denied) => Ok(()),
                Err(failure) => Err(failure.to_string()),
            }
        }
        .boxed()
    }
}

/// What starting from a checkout needs: the checkout and this machine's state directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutRequest {
    pub checkout: PathBuf,
    pub state_dir: PathBuf,
}

impl CheckoutRequest {
    /// The per-machine record of project locations in the state directory.
    pub fn machine_record(&self) -> PathBuf {
        self.state_dir.join(LOCATIONS_FILE)
    }
}

/// The project of a checkout, ready to be opened.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedCheckout {
    pub project_id: String,
    pub authority: AuthorityRecord,
    pub location: Location,
    /// The record of locations the engine opens its project from: the checkout's own record in
    /// its cache directory under a remote authority, the machine's under the local one.
    pub record: PathBuf,
    /// The cache directory, `None` under the local authority (its state is the machine's).
    pub cache_dir: Option<PathBuf>,
}

/// The location of the project `project_id` in `checkout`, with its other parts in `cache_dir`.
pub fn checkout_location(project_id: &str, checkout: &Path, cache_dir: &Path) -> Location {
    Location {
        id: project_id.to_string(),
        folder: checkout.to_path_buf(),
        repository: checkout.to_path_buf(),
        working_copies: cache_dir.join(WORKING_COPIES_DIR),
        state: cache_dir.join(STATE_DIR),
        files: cache_dir.join(FILES_DIR),
        remote: None,
        converted_from: None,
    }
}

/// The project id and the `[authority]` table of the text of a `project.toml`.
pub fn parse_project_file(text: &str) -> Result<(String, AuthorityRecord)> {
    let authority =
        AuthorityRecord::parse_project_toml(text).map_err(|error| anyhow!("{error}"))?;
    let table: toml::Table = text.parse().context("the project file is not TOML")?;
    let id = match table.get("id") {
        Some(toml::Value::String(id)) if !id.trim().is_empty() => id.trim().to_string(),
        _ => anyhow::bail!("the project file names no project id"),
    };
    Ok((id, authority))
}

/// Opens the checkout of `request`: reads its `main`'s project file through `reader`, finds or
/// builds the project's location (see the module docs), probes the remote of a remote authority
/// through `probe`, and makes the cache directory and its record on first use.
pub async fn prepare_checkout(
    request: &CheckoutRequest,
    reader: &dyn CheckoutReader,
    probe: &dyn RemoteProbe,
) -> Result<PreparedCheckout, CheckoutExit> {
    let checkout = std::fs::canonicalize(&request.checkout).map_err(|error| {
        CheckoutExit::failed(format!(
            "cannot open the checkout {}: {error}",
            request.checkout.display()
        ))
    })?;
    let text = reader
        .main_project_file(&checkout)
        .await
        .map_err(|error| CheckoutExit::failed(format!("{error:#}")))?;
    let (project_id, authority) = parse_project_file(&text).map_err(|error| {
        CheckoutExit::failed(format!(
            "the project file of {} cannot be read: {error:#}",
            checkout.display()
        ))
    })?;

    if authority.system == LOCAL {
        let record = request.machine_record();
        let known = RepositoryLocations::load(&record)
            .map_err(|error| CheckoutExit::failed(format!("{error}")))?
            .location(&project_id)
            .cloned();
        let Some(location) = known else {
            return Err(CheckoutExit::not_ready(vec![not_ready_line(
                &project_id,
                LOCAL,
                &format!(
                    "the project {NEEDS_LOCATION_RECORD}, and {} has none for it; add the \
                     project on this machine first",
                    record.display()
                ),
            )]));
        };
        let recorded = std::fs::canonicalize(&location.repository)
            .unwrap_or_else(|_| location.repository.clone());
        if recorded != checkout {
            return Err(CheckoutExit::not_ready(vec![not_ready_line(
                &project_id,
                LOCAL,
                &format!(
                    "{} records its repository at {}, not at the checkout {}",
                    record.display(),
                    location.repository.display(),
                    checkout.display()
                ),
            )]));
        }
        return Ok(PreparedCheckout {
            project_id,
            authority,
            location,
            record,
            cache_dir: None,
        });
    }

    if let Some(remote) = authority
        .remote
        .as_deref()
        .filter(|remote| !remote.trim().is_empty())
        && let Err(reason) = probe.reach(&checkout, remote).await
    {
        return Err(CheckoutExit::not_ready(vec![not_ready_line(
            &project_id,
            &authority.system,
            &format!("remote unreachable: `{remote}` ({reason})"),
        )]));
    }

    let cache_dir = checkout_cache_dir(&request.state_dir, &checkout);
    let location = checkout_location(&project_id, &checkout, &cache_dir);
    let record = make_cache(&cache_dir, &location).map_err(|error| {
        CheckoutExit::failed(format!(
            "cannot make the cache {}: {error:#}",
            cache_dir.display()
        ))
    })?;
    Ok(PreparedCheckout {
        project_id,
        authority,
        location,
        record,
        cache_dir: Some(cache_dir),
    })
}

/// Makes the cache directory and the parts of `location` in it, and records `location` as the
/// only one of the cache's own record.
fn make_cache(cache_dir: &Path, location: &Location) -> Result<PathBuf> {
    for dir in [
        cache_dir,
        &location.working_copies,
        &location.state,
        &location.files,
    ] {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let path = cache_dir.join(CHECKOUT_RECORD_FILE);
    let mut record = RepositoryLocations::load(&path)?;
    for stale in record
        .locations()
        .iter()
        .filter(|known| *known != location)
        .cloned()
        .collect::<Vec<_>>()
    {
        record.forget(&stale)?;
    }
    if record.location(&location.id) != Some(location) {
        record.record(location.clone())?;
    }
    Ok(path)
}

/// The environment variable that names this participant's runner label.
pub const RUNNER_LABEL_VARIABLE: &str = "BONGOS_RUNNER_LABEL";

/// The names (never the values) of the environment variables set in this process, for
/// [`check_readiness`], and the participant's runner label from [`RUNNER_LABEL_VARIABLE`].
pub fn process_environment() -> EngineEnvironment {
    environment_from(std::env::vars_os().map(|(name, value)| {
        (
            name.to_string_lossy().into_owned(),
            value.to_string_lossy().into_owned(),
        )
    }))
}

/// [`process_environment`] of the variables `vars` (name and value).
pub fn environment_from(vars: impl IntoIterator<Item = (String, String)>) -> EngineEnvironment {
    let mut environment = EngineEnvironment::default();
    for (name, value) in vars {
        if name == RUNNER_LABEL_VARIABLE && !value.trim().is_empty() {
            environment.runner_label = Some(value.trim().to_string());
        }
        environment.variables.push(name);
    }
    environment
}

/// Asks `system` what this engine lacks to run project `project_id`; `Err` with one line per
/// missing thing ([`NOT_READY_EXIT_CODE`]) when anything is.
pub async fn check_readiness(
    project_id: &str,
    system: Arc<dyn AuthoritySystem>,
    env: &EngineEnvironment,
) -> Result<(), CheckoutExit> {
    let missing = system.readiness(env).await;
    if missing.is_empty() {
        return Ok(());
    }
    let name = system.record().system.clone();
    Err(CheckoutExit::not_ready(
        missing
            .iter()
            .map(|missing| {
                not_ready_line(
                    project_id,
                    &name,
                    &format!("{}; {}", missing.what, missing.fix),
                )
            })
            .collect(),
    ))
}

/// How long the authority system may take to say what this engine lacks.
pub const READINESS_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs `on_ready` only after `system` says this engine lacks nothing to run project
/// `project_id`, and never when it lacks something or does not answer before `deadline` ends
/// (both a [`NOT_READY_EXIT_CODE`] exit). `deadline` is the bound of [`READINESS_TIMEOUT`].
pub async fn ready_then<R>(
    project_id: &str,
    system: Arc<dyn AuthoritySystem>,
    env: &EngineEnvironment,
    deadline: impl std::future::Future<Output = ()>,
    on_ready: impl FnOnce() -> R,
) -> Result<R, CheckoutExit> {
    let name = system.record().system.clone();
    let readiness = std::pin::pin!(check_readiness(project_id, system, env));
    let deadline = std::pin::pin!(deadline);
    match futures::future::select(readiness, deadline).await {
        futures::future::Either::Left((ready, _)) => ready.map(|()| on_ready()),
        futures::future::Either::Right(((), _)) => {
            Err(CheckoutExit::not_ready(vec![not_ready_line(
                project_id,
                &name,
                &format!(
                    "the authority system did not say what this engine lacks within {}s",
                    READINESS_TIMEOUT.as_secs()
                ),
            )]))
        }
    }
}

/// The line an authority system that cannot be opened for project `project_id` ends with.
pub fn open_refused(project_id: &str, system: &str, error: &anyhow::Error) -> CheckoutExit {
    CheckoutExit::not_ready(vec![not_ready_line(
        project_id,
        system,
        &format!("{error:#}"),
    )])
}
