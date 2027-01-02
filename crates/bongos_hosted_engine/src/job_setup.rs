use crate::pass_seams::{PassState, ambient_actions_options, workflow_repository};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::parts::HostedServices;
use crate::plan::load;
use crate::writers::unix_now;
use crate::{
    fan_out_of, hosted_read_async, hosted_settings_read_kept, hosted_settings_readable, job_budget,
    plan_settings_async, watch_hosted_settings,
};
use anyhow::{Context as _, Result, anyhow, bail};
use bongos_forge::{Forge as _, GhForge, RepoRef};
use bongos_hosted::checkouts::{self, Repository};
use bongos_hosted::dispatch::PassStore;
use bongos_hosted::github_words::{AUTHORITY_REFUSAL, Loaded};
use bongos_hosted::verify_job::VerifyInput;
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::generate::DEFAULT_BRANCH_ENV;
use bongos_hosted_model::note::HostedRun;
use bongos_hosted_model::plan::HostedPlan;
use bongos_lanes::github_host::{
    AGENT_PROBE_TRIES, EvidenceScrubSource, RanChecks, agent_check, in_transaction,
    lane_clone_keep, process_scrub, set_process_scrub_source,
};
use bongos_project_repo::{GithubLanesSettings, ProjectRepo};
use bongos_project_repo_model::authority::RecordKey;
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::pass::{AlertSyncCx, sync_alert_record};

/// `github prepare`: the hosted settings to the observers (the engine-only secrets), the clones
/// of the declared code repositories under `<state dir>/repositories`, and the credential helper
/// of the project checkout for the project token.
pub fn prepare(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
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
        cx.update(|cx| bongos_lanes::hosted_support::install_write_filter(scrub.clone(), cx));
        let headless = std::env::current_exe().context("finding this executable")?;
        let repositories: Vec<Repository> = loaded
            .plan
            .repositories
            .iter()
            .map(|repository| {
                Repository::for_plan(repository, lane_clone_keep(&loaded.plan, &repository.name))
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
            cx.update(bongos_lanes::hosted_support::install_without_token);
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
fn fan_conditions(
    repo: &ProjectRepo,
    loaded: &Loaded,
    cx: &App,
) -> bongos_lanes::hosted_support::Conditions {
    bongos_lanes::hosted_support::Conditions {
        runner_label: bongos_lanes::hosted_support::EngineScope::current(cx).runner,
        remote: bongos_work_engine::branch_sync::shares_remotely(Some(repo)),
        fan_out_setting: GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.fan_out),
        dispatch: loaded.hosted.switches.dispatch,
        fan_cap: fan_out_of(&loaded.hosted, job_budget(cx)),
    }
}

/// Installs the fan placement seam into the workflow engine of this hosted lane job when every
/// placement condition holds ([`bongos_lanes::hosted_support::FanSeam`]); otherwise every spread fan-out runs inside its
/// run. The seam's store is the remote shared state, its git each declared code repository's
/// clone, and its forge the one the workflows run on.
fn install_fan_seam(repo: &ProjectRepo, loaded: &Loaded, cx: &mut App) {
    let conditions = fan_conditions(repo, loaded, cx);
    if let Err(why) = conditions.check() {
        log::info!("github: spread fan-outs run inside their runs: {why}");
        return;
    }
    let remote = match bongos_lanes::hosted_support::remote_authority(repo, cx) {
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
    let parts: bongos_lanes::hosted_support::PartsFactory = Arc::new(move |repository: &str| {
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
        Ok(bongos_lanes::hosted_support::SeamParts {
            store: Box::new(PassState {
                state: state.clone(),
                code: None,
            }),
            git: Box::new(bongos_lanes::hosted_support::RepositoryGit::new(
                git_dir,
                Some(token),
                headless.as_deref(),
            )),
            clock: Box::new(bongos_lanes::hosted_support::FanSystemClock),
            forge: Arc::new(GhForge::new()),
            repo,
            call: ambient_actions_options(),
        })
    });
    let slot = cx.default_global::<bongos_lanes::hosted_support::FanSeamSlot>();
    let mut lifecycle = engine.lifecycle();
    let installed = slot
        .0
        .install(lifecycle.runtime_mut(), &conditions, |label| {
            bongos_lanes::hosted_support::FanSeam::new(
                bongos_lanes::hosted_support::SeamConfig {
                    settings,
                    label: label.to_string(),
                    driver: HostedRun::from_env(),
                    class: bongos_hosted_model::dispatch::WorkClass::Step,
                    tick: bongos_lanes::hosted_support::DEFAULT_TICK,
                    budget,
                },
                parts,
            )
        });
    if installed == bongos_lanes::hosted_support::Installed::New {
        log::info!("github: spread fan-outs are placed in hosted jobs");
    }
}

/// `github preflight`: the runner preflight the profile crate set, then the agent's health read
/// again; nothing when none is set.
pub fn preflight(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let project = repo.location().id.clone();
        let check = cx.update(|cx| {
            let part = HostedServices::get(cx).parts.job.preflight.clone();
            part(&project, cx).on()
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

/// The sandbox probe the verify job runs: a fresh one, as the profile's install steps may have
/// installed the sandbox since this process first asked.
pub const VERIFY_SANDBOX_PROBE: fn() -> Option<String> =
    bongos_confine::sandbox_unavailable_reason_now;

/// The runner checks of the verify job on this runner, for `project`. The profile check runs
/// first, as its install steps may install what the others look for; then the node sandbox (by
/// `sandbox_probe`), the agent CLI (its health read again) and a clone of each of `repositories`.
pub async fn runner_checks(
    project: &str,
    repositories: Vec<Repository>,
    sandbox_probe: impl FnOnce() -> Option<String> + Send + 'static,
    cx: &mut gpui::AsyncApp,
) -> Result<RanChecks> {
    let profile = match cx.update(|cx| {
        let part = HostedServices::get(cx).parts.job.verify.clone();
        part(project, cx).on()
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
    })
}

/// The verify job's alert hook: with alerts on and the alert token set, syncs the failed-verify
/// need of `record` (a pass closes it). Does nothing otherwise: no forge call, no record read.
pub fn verify_alerts(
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
            pass_call: &ambient_actions_options(),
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
}

/// `github verify-job`: the verify job on this runner. Every check runs, then the record
/// is written by one swap ([`bongos_hosted::verify_job`]). A record that says failed is an error
/// with the job's lines, so the workflow step fails.
pub fn verify_job(repo: ProjectRepo, nonce: String, cx: &mut App) -> Task<Result<Value>> {
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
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
            let call = ambient_actions_options();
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
pub fn cache_key(repo: ProjectRepo, profile: String, cx: &mut App) -> Task<Result<Value>> {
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
pub fn warm(repo: ProjectRepo, profile: String, cx: &mut App) -> Task<Result<Value>> {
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
