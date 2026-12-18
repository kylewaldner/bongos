//! The `github` word of the command line, served by the process that holds a project's writer (the
//! host command `github`) and, with no writer, by the app's read mode of the same name.
//!
//! The answers are in `bongos_hosted::github_words`; this module loads what they read (the
//! project's definitions at the commit it shows) and asks the project's authority. Both entry
//! points refuse while `github_lanes.enabled` is off, and every verb refuses under local
//! authority before it reads anything.
//!
//! Three verbs only the writer serves, for `github job`: `give-back` (a claim this engine's lane
//! still holds from an earlier run is released), `prepare` (the declared code repositories are
//! cloned or fetched, the project checkout gets its credential helper, and the engine-only
//! secrets are set from the hosted settings) and `preflight` (the runner preflight of the active
//! profile). The profile crate, which sits above this one, gives the engine-only secrets and the
//! preflight through [`on_hosted_settings`] and [`set_runner_preflight`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_engine_host::{HostCommands, HostHandler, ReadExit, ReadModes};
use bongos_forge::{CallOptions, GhForge};
use bongos_hosted::checkouts::{self, Repository};
use bongos_hosted::github_words::{AUTHORITY_REFUSAL, Loaded, Refusal, answer};
use bongos_hosted::requirements::{PresenceOptions, repo_ref_of_url};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::plan::HostedPlan;
use bongos_project_profile_model::{Profile, parse_profile};
use bongos_project_repo::{
    DefinitionFolders, GithubLanesSettings, PeerIdentity, ProjectRepo, SharedWrites, StateReader,
};
use bongos_project_repo_model::Problem;
use bongos_project_repo_model::authority::{AuthorityRecord, LOCAL};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_work_model::ProjectFile;
use gpui::{App, AppContext as _, Global, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::accept_graph::file_at;
use crate::definitions::{LANES_FILE, LANES_FOLDER};
use crate::read_modes::{location, read_only_repo};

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
    DefinitionFolders::register(HOSTED_FOLDER, validate_hosted_folder, cx);
}

/// The folder of `definitions/` that holds the hosted settings.
const HOSTED_FOLDER: &str = "github";

/// The problems of one file of the `github` folder (`path` relative to `definitions/`): the
/// hosted settings must parse and validate, each problem with its line. Other files are not read.
fn validate_hosted_folder(path: &std::path::Path, text: &str) -> Vec<Problem> {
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

fn is_enabled(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// Whether the project's shared writes are made in its own transaction (local authority). A
/// record that cannot be read counts as local: nothing hosted runs without a known authority.
///
/// A repository with no writer (the read mode) has no opened authority and cannot ask for the
/// writer's record, so its `[authority]` table is read from the project file at the commit it
/// shows.
async fn in_transaction(repo: &ProjectRepo) -> bool {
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

/// Told the hosted settings of a project each time they are read and differ from the last read:
/// `None` when the project has no hosted settings file (or it cannot be read).
pub type HostedSettingsObserver = Rc<dyn Fn(Option<&HostedSettings>, &mut App)>;

/// Runs the runner preflight of the project with this id; an error is the text of the problems.
pub type RunnerPreflight = Rc<dyn Fn(&str, &mut App) -> Task<Result<(), String>>>;

#[derive(Default)]
struct HostedHooks {
    observers: Vec<HostedSettingsObserver>,
    preflight: Option<RunnerPreflight>,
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
            let settings = hosted_settings_shown(&repo).await;
            cx.update(|cx| hosted_settings_read(&project, settings, cx));
        }
    })
    .detach();
}

/// The hosted settings of `repo` at the commit it shows; `None` when there are none or they
/// cannot be read.
async fn hosted_settings_shown(repo: &ProjectRepo) -> Option<HostedSettings> {
    let commit = repo.shown_commit().await.ok()?.0;
    let path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let text = file_at(repo, &commit, &path).await.ok()??;
    HostedSettings::parse(&text).ok()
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
        let settings = hosted_settings_shown(&repo).await;
        cx.update(|cx| {
            hosted_settings_read(&project, settings, cx);
            watch_hosted_settings(&repo, cx);
        });
        let loaded = load(&repo, true).await?;
        let headless = std::env::current_exe().context("finding this executable")?;
        let repositories: Vec<Repository> = loaded
            .plan
            .repositories
            .iter()
            .map(|repository| Repository {
                name: repository.name.clone(),
                url: repository.url.clone(),
                token_variable: repository.token.clone(),
            })
            .collect();
        let clones = checkouts::prepare(paths::state_dir(), &headless, &repositories)
            .await
            .map_err(|error| anyhow!("{error}"))?;
        if let Some(token) = loaded.hosted.tokens.project.as_deref() {
            checkouts::configure_checkout(&repo.location().repository, token, &headless).await?;
        }
        Ok(json!({
            "message": format!("prepared: {} code repositories", clones.len())
        }))
    })
}

/// `github preflight`: the runner preflight the profile crate set; nothing when none is set.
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
                check.await.map_err(|problems| anyhow!(problems))?;
                Ok(json!({ "message": "the runner preflight passed" }))
            }
        }
    })
}

/// `github give-back`: a claim this engine's lane of `kind` still holds from an earlier run (a
/// hosted run's claim another run took) is released, keeping nothing. A plain release.
fn give_back(repo: ProjectRepo, kind: String, cx: &mut App) -> Task<Result<Value>> {
    let remote = crate::host::remote_authority(&repo, cx);
    let runner = crate::engine_scope::EngineScope::current(cx).runner;
    let run = bongos_hosted_model::note::HostedRun::from_env();
    let waiter = crate::remote_claims::ExecutorWaiter::new(cx.background_executor().clone());
    cx.background_spawn(async move {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            return Ok(json!({ "message": "no shared state: nothing to give back" }));
        };
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let released = crate::remote_claims::give_back_earlier(
            remote.state.as_ref(),
            &remote.engine,
            &lane,
            runner.as_deref(),
            run.as_ref(),
            remote.retry,
            &waiter,
        )
        .await
        .map_err(|error| anyhow!("{error}"))?;
        Ok(json!({
            "message": if released.is_some() {
                "gave back an earlier run's claim"
            } else {
                "no earlier claim to give back"
            }
        }))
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
        "give-back" => {
            let Some(kind) = payload["kind"].as_str().map(str::to_string) else {
                return Task::ready(Err(anyhow!("github give-back names no lane kind")));
            };
            return give_back(repo, kind, cx);
        }
        _ => {}
    }
    cx.background_spawn(async move {
        let message = run(&repo, &verb, &args, true)
            .await
            .map_err(|refusal| anyhow!(refusal.message))?;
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
                "github needs a verb: requirements, status, dispatch, job, finish, prepare or verify-job",
            )));
        };
        let repo = read_only_repo(&location(cx)?)?;
        Ok((verb.clone(), rest.to_vec(), repo))
    })();
    let (verb, rest, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        run(&repo, &verb, &rest, true)
            .await
            .map_err(|refusal| anyhow::Error::new(ReadExit::message(refusal.code, refusal.message)))
    })
}

/// Answers `verb` for `repo`: the authority first, then what the verb reads.
async fn run(
    repo: &ProjectRepo,
    verb: &str,
    args: &[String],
    enabled: bool,
) -> Result<String, Refusal> {
    let local = in_transaction(repo).await;
    let loaded = if !local && matches!(verb, "requirements" | "status") {
        Some(load(repo, enabled).await.map_err(|error| Refusal {
            code: 1,
            message: format!("{error:#}"),
        })?)
    } else {
        None
    };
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
/// not parse is left out, as the profile crate leaves it out.
pub(crate) async fn profiles_at(repo: &ProjectRepo, commit: &str) -> Result<Vec<Profile>> {
    let folder = format!("{DEFINITIONS_DIR}/profiles/");
    let listed = repo
        .git()
        .run(
            &repo.location().repository,
            &["ls-tree", "--name-only", commit, "--", &folder],
        )
        .await?;
    let mut profiles = Vec::new();
    for entry in listed.lines().filter(|line| !line.trim().is_empty()) {
        let path = format!("{entry}/profile.toml");
        let Some(text) = file_at(repo, commit, &path).await? else {
            continue;
        };
        match parse_profile(&path, &text) {
            Ok(profile) => profiles.push(profile),
            Err(problem) => log::warn!("github: {problem}; the profile is left out"),
        }
    }
    Ok(profiles)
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

/// The project's definitions at the commit it shows, as the answers read them, with the
/// project's profiles and the current hash of each workflow of the project and shipped layers.
/// Owners known to be personal accounts are not known here: a secret missing from a repository
/// stays `unknown`.
async fn load(repo: &ProjectRepo, enabled: bool) -> Result<Loaded> {
    let commit = repo.shown_commit().await?.0;
    let hosted_path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let hosted = match file_at(repo, &commit, &hosted_path).await? {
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
    let project_text = file_at(repo, &commit, &project_path)
        .await?
        .with_context(|| format!("{project_path} is not in the project"))?;
    let project: ProjectFile =
        toml::from_str(&project_text).with_context(|| format!("reading {PROJECT_FILE}"))?;
    let lanes_path = format!("{DEFINITIONS_DIR}/{LANES_FOLDER}/{LANES_FILE}");
    let lanes_text = file_at(repo, &commit, &lanes_path)
        .await?
        .unwrap_or_else(|| "schema = 1\n".to_string());
    let lanes = bongos_lanes_model::parse(&lanes_text)
        .map_err(|error| anyhow!("{lanes_path}: line {}: {}", error.line, error.message))?;
    let profiles = profiles_at(repo, &commit).await?;
    let plan = HostedPlan::build(&project, &hosted, &lanes, &profiles).map_err(|errors| {
        anyhow!(
            "the hosted plan cannot be built: {}",
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;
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
    let options = PresenceOptions {
        call: CallOptions::default(),
        project_repository: remote.as_deref().and_then(repo_ref_of_url),
        user_owners: Default::default(),
    };
    Ok(Loaded {
        enabled,
        hosted,
        plan,
        options,
        current_hash: Box::new(move |workflow, layer| match layer {
            "project" => hashes.get(workflow).cloned(),
            "shipped" => bongos_workflow::definitions::shipped_definition_hash(workflow),
            _ => None,
        }),
    })
}
