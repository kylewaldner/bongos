use crate::pass_seams::{fix_items_of, records_of};
use std::collections::BTreeMap;

use ::settings::Settings as _;
use anyhow::{Context as _, Result, anyhow};
use bongos_definitions_check_model::DefinitionFiles;
use bongos_forge::CallOptions;
use bongos_hosted::github_words::Loaded;
use bongos_hosted::requirements::{PresenceOptions, repo_ref_of_url};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::plan::HostedPlan;
use bongos_project_profile_model::{Profile, parse_profile};
use bongos_project_repo::{GithubLanesSettings, ProjectRepo, SharedWrites};
use bongos_project_repo_model::authority::{RecordKey, RecordKind};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work_model::ProjectFile;
use gpui::App;

use crate::PlanSettings;
use crate::writers::unix_now;
use bongos_hosted::dispatch::Records;
use bongos_lanes::github_host::{
    HOSTED_FILE, TRIGGERS_DEFINITIONS_FILE, project_file_path, push_branches, triggers_text_at,
};
use bongos_lanes::hosted_support::{LANES_FILE, LANES_FOLDER, file_at};

/// The profiles of `repo` at `commit` (`definitions/profiles/<slug>/profile.toml`); one that does
/// not parse is left out, as the profile crate leaves it out ([`load_at`] reads the same files
/// and parses them in [`plan_from_files`]).
#[cfg(test)]
pub async fn profiles_at(repo: &ProjectRepo, commit: &str) -> Result<Vec<Profile>> {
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
pub async fn project_workflow_hashes(repo: &ProjectRepo, commit: &str) -> BTreeMap<String, String> {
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
    let (lanes, _tree) = bongos_lanes::hosted_support::load_with_tree(repo.location(), usize::MAX)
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
pub fn fix_items_in(
    records: &Records,
    queue: Option<&str>,
) -> Option<Vec<bongos_hosted::alert_needs::FixItem>> {
    let stored = records.get(&RecordKey::Queue(queue?.to_string()))?;
    fix_items_of(&stored.body).ok()
}

/// The held tasks and the pause of `records` (a read of [`read_status_records`] or of
/// [`held_read`]), judged against the fix queue `fix_queue` names.
pub fn held_view_of(
    records: &Records,
    fix_queue: Option<&str>,
) -> bongos_hosted::alert_needs::HeldView {
    let items = fix_items_in(records, fix_queue);
    bongos_hosted::alert_needs::HeldView::from_records(records, items.as_deref())
}

/// Adds to `records` the `hosted/evidence-<run>` record of each halted task's run.
async fn read_held_evidence(
    repo: &ProjectRepo,
    records: &mut Records,
    fix_queue: Option<&str>,
) -> Result<()> {
    let items = fix_items_in(records, fix_queue);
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

/// The name of the fix queue the hosted settings of `repo` name, when they name one.
async fn fix_queue_of(repo: &ProjectRepo) -> Result<Option<String>> {
    Ok(hosted_settings_of(repo).await?.self_healing.queue)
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
    let queue = fix_queue_of(repo).await?;
    let mut keys = held_keys(repo, queue.as_deref()).await?;
    keys.push(RecordKey::Hosted(
        bongos_hosted::dispatch::PASS_RECORD.to_string(),
    ));
    let mut records = read_fresh_records(repo, &keys).await?;
    read_held_evidence(repo, &mut records, queue.as_deref()).await?;
    Ok(held_view_of(&records, queue.as_deref()))
}

/// The task record keys `status` reads for the endings: those of `ids` with self-healing on, none
/// with it off.
pub fn status_task_keys(
    self_healing: bool,
    ids: impl IntoIterator<Item = bongos_lanes_model::TaskId>,
) -> Vec<RecordKey> {
    if !self_healing {
        return Vec::new();
    }
    ids.into_iter()
        .filter_map(|id| bongos_lanes::hosted_support::task_key(&id).ok())
        .collect()
}

/// Reads `keys` fresh together with what [`read_status_records`] reads.
pub async fn read_records_with_status(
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
pub async fn remote_records_with_status(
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

#[cfg(test)]
mod tests {
    use bongos_lanes::github_host::push_branches;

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
}
