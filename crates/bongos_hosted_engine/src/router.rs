//! The router of the `github` word: the host command `github`, served by the process that holds a
//! project's writer, and the read mode of the same name, served with no writer. Each verb goes to
//! the part of `bongos_lanes::github_host` that serves it, or to the command line's `run`.

use std::rc::Rc;

use crate::give_back::give_back;
use crate::job_setup::{cache_key, preflight, prepare, verify_job, warm};
use crate::job_verbs::{
    cancel_check, claim_firing_verb, clear_pause, evidence_read, healing, planned_pick,
    release_task, run_live_answer,
};
use crate::plan::{
    api_limits, fan_cap, held_view_of, live_counts, load, planned_kinds, read_status_records,
};
use crate::writers::{evidence_write, progress, unix_now};
use crate::{PlanSettings, plan_settings};
use anyhow::{Context as _, Result, anyhow, bail};
use bongos_engine_host::{HostCommands, HostHandler, ReadExit, ReadModes};
use bongos_forge::GhForge;
use bongos_hosted::github_words::{Refusal, answer};
use bongos_hosted_model::github_request::{GithubRoute, GithubVerb, RoutedVerb};
use bongos_lanes::github_host::{
    GITHUB_NAMESPACE, GITHUB_OFF, in_transaction, is_enabled, run_reporting,
};
use bongos_lanes::hosted_support::{location, read_only_repo};
use bongos_project_repo::{PeerIdentity, ProjectRepo, StateReader};
use bongos_project_repo_model::authority::RecordKey;
use bongos_work_engine::project_repos::OpenProjectRepos;
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};

/// Serves the host command and the read mode `github`.
pub fn register(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(GITHUB_NAMESPACE, handler, cx);
    ReadModes::register_async(GITHUB_NAMESPACE, github_mode, cx);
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
        GithubVerb::Dispatch => return crate::pass::dispatch(repo, route.report, cx),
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
        GithubVerb::Branch => return crate::branch::branch(repo, payload, cx),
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
