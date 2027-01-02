use crate::pass_seams::{
    CodeRefs, HostHealth, HostMerged, HostSeams, HostWarm, HostWatch, PassState,
    ambient_actions_options, fix_items_of, workflow_repository,
};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::parts::HostedServices;
use crate::pass_queues::{HostedQueues, hosted_explain};
use crate::plan::load;
use crate::{
    hosted_read_async, hosted_settings_read, hosted_settings_shown, job_budget_async,
    plan_settings_async, watch_hosted_settings,
};
use anyhow::{Context as _, Result, anyhow, bail};
use bongos_forge::{CallOptions, Forge as _, GhForge, RepoRef};
use bongos_hosted::checkouts::Repository;
use bongos_hosted::dispatch::{PassOptions, PassStore, PassWrite, run_pass};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::requirements::repo_ref_of_url;
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::generate::DEFAULT_BRANCH_ENV;
use bongos_hosted_model::plan::HostedPlan;
use bongos_lanes::github_host::{
    ItemGiveBackRequest, POOLS_DEFINITIONS_FILE, QUEUES_DEFINITIONS_FILE, definitions_text_at,
    in_transaction, publish_hosted_view, task_facts, triggers_text_at, watcher_files_at,
    with_record_results,
};
use bongos_pools::hosted_pass::{PassHoldsRequest, PassTriggersRequest};
use bongos_project_repo::{GithubLanesSettings, ProjectRepo};
use bongos_project_repo_model::authority::RecordKey;
use bongos_work_engine::pr_watch;
use gpui::{App, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::view::{hosted_view, warm_runs_listed};

/// `github dispatch [--report]`: one dispatcher pass. It sets the engine-only secrets from the
/// hosted settings first (as `github prepare` does), since a dispatcher runs no prepare.
pub fn dispatch(repo: ProjectRepo, report_only: bool, cx: &mut App) -> Task<Result<Value>> {
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    let read = repo
        .state()
        .ok_or_else(|| anyhow!("the project's state is not open"))
        .and_then(|state| state.read(bongos_lanes::hosted_support::read_pick_state));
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
        let (mut lanes, mut tree) =
            bongos_lanes::hosted_support::load_with_tree(repo.location(), usize::MAX).await?;
        // The results live in the engines' work stores, not in the definitions: the tasks' remote
        // records carry them to this pass.
        let task_keys: Vec<RecordKey> = lanes
            .graph
            .walk()
            .filter_map(|task| bongos_lanes::hosted_support::task_key(&task.id).ok())
            .collect();
        match remote.state.read_fresh(&task_keys).await {
            Ok(fresh) => {
                let results = bongos_lanes::hosted_support::record_results(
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
        let call = ambient_actions_options();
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
        // The watcher declarations in force at that commit.
        let watcher_files = match &shown {
            Ok(commit) => watcher_files_at(&repo, commit).await,
            Err(error) => Err(format!("{error:#}")),
        };
        // The project's halt and alert triggers, one for each step that fires them, made before
        // the pass's thread starts (they fire nothing when none are set).
        let (watch_triggers, health_triggers) = cx.update(|cx| {
            let stop_triggers = HostedServices::get(cx).parts.healing.stop_triggers.clone();
            (stop_triggers(&project, cx), stop_triggers(&project, cx))
        });
        let watch = cx
            .update(|cx| {
                let part = HostedServices::get(cx).parts.pass.watch.clone();
                part(watcher_files, cx).on()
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
                .map(|repository| Repository::for_plan(repository, Vec::new()))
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
            let part = HostedServices::get(cx).parts.pass.item_give_back.clone();
            part(
                ItemGiveBackRequest {
                    project: project.clone(),
                    engine: request.engine.clone(),
                    state: request.state.clone(),
                    retry: request.retry,
                    self_healing: request.self_healing.clone(),
                    queues_text: request.queues_text.clone(),
                },
                cx,
            )
            .on()
        });
        let triggers = cx.update(|cx| {
            let part = HostedServices::get(cx).parts.pass.triggers.clone();
            part(request, cx).on()
        });
        // The health step also releases the pool holds of hosted jobs that died, only with the job
        // budget on.
        let budget = job_budget_async(&cx);
        let holds = cx.update(|cx| {
            if !budget {
                return None;
            }
            let part = HostedServices::get(cx).parts.pass.holds.clone();
            part(
                PassHoldsRequest {
                    project: project.clone(),
                    pools_text,
                },
                cx,
            )
            .on()
        });
        // The health step files its stops only with self-healing on; off, no sink is even asked
        // for.
        let health_sink = if loaded.hosted.self_healing.enabled {
            cx.update(|cx| {
                let stop_sink = HostedServices::get(cx).parts.healing.stop_sink.clone();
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
        let pipelining = cx.update(|cx| bongos_lanes::hosted_support::pipelining_setting(cx));
        let view_settings = loaded.hosted.clone();
        let view_kinds = kinds.clone();
        // The queues whose fixes' links the plan follows: none while `queues.links` is off.
        // The fix queue is read too while self-healing is on, for the health step's releases; the
        // plan follows the links of the link queues alone.
        let queue_names = cx.update(|cx| {
            let part = HostedServices::get(cx).parts.pass.queues.clone();
            part(&lanes.table, &kinds, &loaded.hosted.self_healing, cx)
        });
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
                let lines = if report_only {
                    Vec::new()
                } else {
                    let alert_forge = GhForge::new().with_timeout(ALERT_CALL_TIMEOUT);
                    let env = |name: &str| std::env::var(name).ok();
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
                        read: &fix_items_of,
                        time_limits: alert_time_limits,
                    })
                };
                (report, warm_runs, lines)
            });
            tx.send(result).ok();
        });
        let (report, warm_runs, alert_lines) = rx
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
                bongos_lanes::hosted_support::ExecutorWaiter::new(cx.background_executor().clone());
            for verdict in &merged {
                let result = bongos_lanes::hosted_support::ClaimResult {
                    kind: bongos_work_model::ResultKind::Pr,
                    url: Some(verdict.url.clone()),
                    state: Some(verdict.state),
                    landed: landing_tree.as_ref().and_then(|tree| {
                        pr_watch::landed_of(verdict, tree, bongos_work_model::now())
                    }),
                };
                let task = bongos_lanes_model::TaskId::new(verdict.task.clone());
                if let Err(error) = bongos_lanes::hosted_support::publish_result(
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
        for line in &alert_lines {
            text.push_str("github dispatch: ");
            text.push_str(line);
            text.push('\n');
        }
        Ok(json!({ "message": with_fix_lines(text, &fix_lines) }))
    })
}

/// The pass's answer `text` with a `fix` line for each of `lines`.
pub fn with_fix_lines(mut text: String, lines: &[String]) -> String {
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
pub struct AfterPass<'a> {
    /// The provider, as it is: never a retrying wrapper, which forwards no issue call.
    pub forge: &'a dyn bongos_forge::Forge,
    /// The pass's own call options: the project repository's visibility is read with them, never
    /// with the alert token, which cannot see a private project repository.
    pub pass_call: &'a CallOptions,
    pub store: &'a dyn PassStore,
    /// The pass's time, unix seconds.
    pub now: u64,
    /// The value of a variable: the alert token and the secrets the scrub hides.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub settings: &'a HostedSettings,
    pub plan: &'a HostedPlan,
    /// The project's id, which the issues' markers name.
    pub project: &'a str,
    /// The project repository (the checkout's `origin`), when known.
    pub project_repository: Option<&'a RepoRef>,
    pub report: &'a bongos_hosted::dispatch::PassReport,
    /// Reads the items of the fix queue's record body ([`fix_items_of`]).
    pub read: &'a dyn Fn(&str) -> Result<Vec<bongos_hosted::alert_needs::FixItem>, String>,
    /// Whether a run at the job time limit is reported (`github_lanes.run_reporting`).
    pub time_limits: bool,
}

/// The alert sync after a pass: with alerts on, the needs of the pass's read are collected, the
/// alert repository is synced with them through the alert token (read from the environment by
/// the name `[alerts] token` gives), and `hosted/alerts` is swapped at the version the pass read
/// (a lost swap reads it again and syncs once more). Returns the report's `alerts:` lines.
///
/// With alerts off it calls nothing, reads no token and no record, and returns nothing. It never
/// fails the pass and changes nothing of the pass record, a start or a claim; it holds no lock.
/// A pass that ended early (`failure` set, as a rate limit leaves it) still syncs, but its plan
/// and watchers saw too little to close a held dispatch or a watcher's issue.
pub fn alerts_after_pass(after: AfterPass<'_>) -> Vec<String> {
    if !after.settings.alerts.is_on() {
        return Vec::new();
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
pub struct AlertSyncCx<'a> {
    pub forge: &'a dyn bongos_forge::Forge,
    pub pass_call: &'a CallOptions,
    pub store: &'a dyn PassStore,
    pub now: u64,
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub settings: &'a HostedSettings,
    pub plan: &'a HostedPlan,
    pub project: &'a str,
    pub project_repository: Option<&'a RepoRef>,
}

/// Syncs the alert repository with `collected` and swaps `hosted/alerts` at the version of
/// `stored` (a lost swap reads it again and syncs once more). Returns the `alerts:` lines.
pub fn sync_alert_record(
    after: &AlertSyncCx<'_>,
    collected: &bongos_hosted::alert_needs::Collected,
    stored: Option<bongos_hosted::dispatch::Stored>,
) -> Vec<String> {
    use bongos_hosted::alert_sync::{ALERT_CHECK_EVERY, SyncInput, sync};
    use bongos_hosted_model::alerts::{ALERTS_RECORD, AlertsRecord, SyncOutcome as Outcome};

    let alerts = &after.settings.alerts;
    if !alerts.is_on() {
        return Vec::new();
    }
    let Some(alert_repo) = alerts.issue_repository.as_deref().and_then(RepoRef::parse) else {
        return vec!["alerts: the alert repository is not owner/name; nothing is written".into()];
    };
    let Some(token_name) = alerts.token.as_deref() else {
        return vec!["alerts: no alert token is named ([alerts] token); nothing is written".into()];
    };
    let Some(token) = (after.env)(token_name).filter(|value| !value.is_empty()) else {
        return vec![format!(
            "alerts: the alert token {token_name} is not set; nothing is written (it must be a \
             fine-grained token that can only manage the issues of the alert repository)"
        )];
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
        let body = match outcome.record.to_toml() {
            Ok(body) => body,
            Err(error) => {
                lines.extend(outcome.notes);
                lines.push(format!("alerts: {error}; the record is not written"));
                return lines;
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
                return lines;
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
                return lines;
            }
        }
    }
    lines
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
